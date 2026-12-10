import { appendFileSync, cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { loadRulesConfig } from "../src/rules/config.ts";
import { openDatabase } from "../src/store/db.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");

interface Seen {
  path: string;
  authorization: string | null;
  body: { model: string; state: string; questions: { real: { type: string; instructions: string } } };
}

const seen: Seen[] = [];
/** P(real) by rule: idempotency 0.9 (confirmed), forbidden 0.1 (rejected), anything else 0.5 (uncertain). */
const probabilityOf = (state: string) => (state.includes("Rule: idempotency") ? 0.9 : state.includes("Rule: forbidden") ? 0.1 : 0.5);
let respond: (state: string) => Response = (state) => Response.json({ id: "r1", answers: { real: { type: "noul", noul: probabilityOf(state) } } });

let server: ReturnType<typeof Bun.serve>;
let endpoint: string;
const tmps: string[] = [];

beforeAll(() => {
  server = Bun.serve({
    port: 0,
    async fetch(req) {
      const body = (await req.json()) as Seen["body"];
      seen.push({ path: new URL(req.url).pathname, authorization: req.headers.get("authorization"), body });
      return respond(body.state);
    },
  });
  endpoint = `http://127.0.0.1:${server.port}`;
});

afterAll(() => {
  server.stop(true);
});

afterEach(() => {
  seen.length = 0;
  respond = (state) => Response.json({ id: "r1", answers: { real: { type: "noul", noul: probabilityOf(state) } } });
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

function copyFixture(decision?: string): string {
  const dir = mkdtempSync(join(tmpdir(), "skim-decision-"));
  tmps.push(dir);
  cpSync(FIXTURE, dir, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  if (decision !== undefined) appendFileSync(join(dir, ".skim-rules.yaml"), `\ndecision:\n${decision}`);
  return dir;
}

const enabled = () => `  enabled: true\n  endpoint: ${endpoint}/\n  model: jev-test\n  concurrency: 2\n`;

type CheckedFinding = FindingFact & { verdict: { verdict: string; probability: number; model: string; stale: boolean } | null };

async function check(root: string, extra: string[] = [], env: Record<string, string> = {}) {
  const baseEnv = { ...process.env };
  delete baseEnv.SKIM_DECISION_API_KEY;
  const p = Bun.spawn(["bun", CLI, "check", "--root", root, "--json", ...extra], { env: { ...baseEnv, ...env }, stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  const json = stdout ? (JSON.parse(stdout) as { caveats: string[]; data: { findings: CheckedFinding[] } }) : null;
  return { code, stderr, json, findings: json?.data.findings ?? [] };
}

const ruleOf = (f: { ruleId: string }) => f.ruleId.split(":")[0];

function storedVerdicts(root: string) {
  const store = openDatabase(join(root, ".skim", "skim.db"));
  try {
    return new Map(store.listFindings().map((f) => [ruleOf(f), store.getVerdict(f.id)]));
  } finally {
    store.close();
  }
}

describe("decision model", () => {
  test("disabled by default: no requests, no verdicts, hide-rejected is a no-op", async () => {
    const root = copyFixture();
    const r = await check(root, ["--hide-rejected"]);
    expect(r.code).toBe(1);
    expect(r.findings).toHaveLength(4);
    expect(r.findings.every((f) => f.verdict === null)).toBe(true);
    expect(r.json!.caveats.some((c) => c.includes("decision model is off"))).toBe(true);
    expect(seen).toHaveLength(0);
  });

  test("enabled: one request per finding, threshold mapping, then cached until the evidence changes", async () => {
    const root = copyFixture(enabled());
    const first = await check(root);
    expect(first.code).toBe(1);
    expect(seen).toHaveLength(4);
    for (const s of seen) {
      expect(s.path).toBe("/v1/systemone");
      expect(s.body.model).toBe("jev-test");
      expect(typeof s.body.state).toBe("string");
      expect(s.body.questions.real.type).toBe("noul");
    }
    const byRule = Object.fromEntries(first.findings.map((f) => [ruleOf(f), f.verdict?.verdict]));
    expect(byRule).toEqual({ idempotency: "confirmed", forbidden: "rejected", "no-circular": "uncertain" });
    const stored = storedVerdicts(root);
    expect(stored.get("forbidden")).toMatchObject({ verdict: "rejected", probability: 0.1, model: "jev-test" });

    const second = await check(root);
    expect(second.code).toBe(1);
    expect(seen).toHaveLength(4);

    const webhooks = join(root, "src/routes/webhooks.ts");
    writeFileSync(webhooks, readFileSync(webhooks, "utf8").replace('"payment_intent.succeeded"', '"payment_intent.created"'));
    const third = await check(root);
    expect(seen).toHaveLength(5);
    expect(seen[4]!.body.state).toContain("payment_intent.created");
    expect(third.findings.every((f) => f.verdict !== null && !f.verdict.stale)).toBe(true);
  });

  test("hide-rejected hides the rejected finding when enabled", async () => {
    const root = copyFixture(enabled());
    const r = await check(root, ["--hide-rejected"]);
    expect(r.findings.map(ruleOf).sort()).toEqual(["idempotency", "idempotency", "no-circular"]);
  });

  test("a failing or malformed answer fails check with exit 3 naming the endpoint, and stores no verdict for it", async () => {
    const failures = [() => new Response("overloaded", { status: 500 }), () => Response.json({ answers: { real: { type: "noul", noul: 1.5 } } })];
    for (const bad of failures) {
      const root = copyFixture(enabled());
      respond = (state) => (state.includes("Rule: no-circular") ? bad() : Response.json({ answers: { real: { type: "noul", noul: probabilityOf(state) } } }));
      const r = await check(root);
      expect(r.code).toBe(3);
      expect(r.stderr).toContain(`${endpoint}/v1/systemone`);
      expect(storedVerdicts(root).get("no-circular")).toBeNull();
    }
  });

  test("SKIM_DECISION_API_KEY is sent as a Bearer token, and no Authorization header without it", async () => {
    const root = copyFixture(enabled());
    await check(root, ["--rule", "forbidden"]);
    expect(seen.map((s) => s.authorization)).toEqual([null]);
    const other = copyFixture(enabled());
    await check(other, ["--rule", "forbidden"], { SKIM_DECISION_API_KEY: "secret-key" });
    expect(seen.map((s) => s.authorization)).toEqual([null, "Bearer secret-key"]);
  });

  test("config validation names the missing fields and inverted thresholds", async () => {
    const root = copyFixture("  enabled: true\n");
    expect(() => loadRulesConfig(root)).toThrow(/decision\.endpoint: required when decision\.enabled is true[\s\S]*decision\.model: required/);
    const r = await check(root);
    expect(r.code).toBe(3);
    expect(r.stderr).toContain("decision.endpoint: required");
    const inverted = copyFixture(`${enabled()}  confirmAbove: 0.4\n  rejectBelow: 0.4\n`);
    expect(() => loadRulesConfig(inverted)).toThrow(/decision\.rejectBelow: must be below confirmAbove/);
    expect(loadRulesConfig(copyFixture()).decision).toEqual({ enabled: false });
  });
});
