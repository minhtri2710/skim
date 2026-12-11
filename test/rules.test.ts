import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { loadRulesConfig } from "../src/rules/config.ts";
import { runChecks } from "../src/rules/check.ts";
import { toSarif } from "../src/rules/sarif.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const tmps: string[] = [];
afterEach(() => {
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

function copyFixture(): string {
  const dir = mkdtempSync(join(tmpdir(), "skim-rules-"));
  tmps.push(dir);
  cpSync(FIXTURE, dir, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  return dir;
}

async function check(root: string): Promise<FindingFact[]> {
  const store = openDatabase(":memory:");
  await indexAt(root, store);
  return await runChecks(loadWorkspace(root), store);
}

function edit(root: string, file: string, from: string, to: string): void {
  const path = join(root, file);
  const text = readFileSync(path, "utf8");
  if (!text.includes(from)) throw new Error(`${from} not in ${file}`);
  writeFileSync(path, text.replace(from, to));
}

const summary = (fs: readonly FindingFact[]) => fs.map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine}`).sort();

const fixtureStore = openDatabase(":memory:");
await indexAt(FIXTURE, fixtureStore);

describe("rules on the fixture", async () => {
  const store = fixtureStore;
  const findings = await runChecks(loadWorkspace(FIXTURE), store);

  test("one forbidden ui->db finding, one cycle, and idempotency findings for the unguarded webhook and consumer only", async () => {
    expect(summary(findings)).toEqual([
      "forbidden:ui-not-to-db src/ui/view.ts:1",
      "idempotency src/consumers/payment.ts:10",
      "idempotency src/routes/webhooks.ts:16",
      "no-circular src/util/format.ts:1",
    ]);
    expect(findings.some((f) => f.ruleId === "idempotency" && JSON.stringify(f.evidence).includes("handleRefund"))).toBe(false);
    const cycle = findings.find((f) => f.ruleId === "no-circular")!;
    expect((cycle.evidence as { members: string[] }).members).toEqual(["src/util/format.ts", "src/util/money.ts"]);
  });

  test("idempotency evidence carries the path, the write and its statement slice", async () => {
    const f = findings.find((x) => x.location.file === "src/routes/webhooks.ts")!;
    const e = f.evidence as { entryPoint: { detail: string }; effect: { operation: string }; slices: { lines: { reason: string }[] }[] };
    expect(e.entryPoint.detail).toBe("POST /webhooks/stripe");
    expect(e.effect.operation).toBe("insert");
    expect(e.slices[0]!.lines.map((l) => l.reason)).toEqual(["param", "data", "data", "control", "sink"]);
    expect(f.severity).toBe("error");
  });

  test("findings are stored and identical across runs", async () => {
    expect(store.listFindings().map((f) => f.id)).toEqual(findings.map((f) => f.id));
    expect((await runChecks(loadWorkspace(FIXTURE), store)).map((f) => f.id)).toEqual(findings.map((f) => f.id));
    expect((await check(FIXTURE)).map((f) => f.id)).toEqual(findings.map((f) => f.id));
  });

  test("SARIF 2.1.0 output is valid JSON with one result per finding", async () => {
    const sarif = JSON.parse(JSON.stringify(toSarif(findings, "0.0.0"))) as {
      version: string;
      runs: { tool: { driver: { rules: { id: string }[] } }; results: { ruleId: string; ruleIndex: number; level: string }[] }[];
    };
    expect(sarif.version).toBe("2.1.0");
    const run = sarif.runs[0]!;
    expect(run.results).toHaveLength(findings.length);
    for (const r of run.results) expect(run.tool.driver.rules[r.ruleIndex]!.id).toBe(r.ruleId);
    expect(run.results.map((r) => r.level).sort()).toEqual(["error", "error", "error", "warning"]);
  });
});

describe("benchmark idempotency corpus without installed packages", () => {
  test("flags the unguarded webhook insert, not the upsert or the read-checked one", async () => {
    const corpus = join(import.meta.dir, "..", "bench", "corpus", "idempotency", "ts");
    const root = mkdtempSync(join(tmpdir(), "skim-corpus-"));
    tmps.push(root);
    cpSync(corpus, root, { recursive: true, filter: (src) => !/\/(\.skim|node_modules)(\/|$)/.test(src) });
    expect(existsSync(join(root, "node_modules"))).toBe(false);
    expect(summary((await check(root)).filter((f) => f.ruleId === "idempotency"))).toEqual(["idempotency src/server.ts:10"]);
  });
});

describe("idempotency guards", () => {
  const webhookFindings = (fs: readonly FindingFact[]) => fs.filter((f) => f.ruleId === "idempotency" && f.location.file === "src/routes/webhooks.ts");

  test("a db read feeding an early return before the write is a guard", async () => {
    const root = copyFixture();
    edit(
      root,
      "src/routes/webhooks.ts",
      "  if (event.type ===",
      "  const seen = await prisma.payment.findUnique({ where: { eventId: event.id } });\n  if (seen) return res.status(200).send();\n  if (event.type ===",
    );
    expect(webhookFindings(await check(root))).toEqual([]);
  });

  test("a read whose result does not decide anything is not a guard", async () => {
    const root = copyFixture();
    edit(root, "src/routes/webhooks.ts", "  if (event.type ===", "  await prisma.payment.findUnique({ where: { eventId: event.id } });\n  if (event.type ===");
    expect(webhookFindings(await check(root))).toHaveLength(1);
  });

  test("a dedupe check through a wrapper function counts as a db read", async () => {
    const root = copyFixture();
    edit(root, "src/routes/webhooks.ts", 'import { prisma } from "../db";', 'import { findOrder, prisma } from "../db";');
    edit(root, "src/routes/webhooks.ts", "  if (event.type ===", "  if (await findOrder(event.id)) throw new Error(\"duplicate\");\n  if (event.type ===");
    expect(webhookFindings(await check(root))).toEqual([]);
  });

  test("an upsert earlier on the path is a guard", async () => {
    const root = copyFixture();
    edit(
      root,
      "src/routes/webhooks.ts",
      "  if (event.type ===",
      "  await prisma.refund.upsert({ where: { eventId: event.id }, create: { id: event.id, eventId: event.id, amountCents: 0 }, update: {} });\n  if (event.type ===",
    );
    expect(webhookFindings(await check(root))).toEqual([]);
  });

  test("an idempotency key header on the path is a guard", async () => {
    const root = copyFixture();
    edit(root, "src/routes/webhooks.ts", "  const payment = { id: event.data.id,", "  const payment = { id: req.headers[\"idempotency-key\"] ?? event.data.id,");
    expect(webhookFindings(await check(root))).toEqual([]);
  });

  test("extraGuards patterns match path lines", async () => {
    const root = copyFixture();
    edit(root, "src/routes/webhooks.ts", "  if (event.type ===", "  if (event.type === \"x\" || withLock(event.id)) return res.send();\n  if (event.type ===");
    edit(root, "src/routes/webhooks.ts", "export const webhooksRouter", "declare function withLock(id: string): boolean;\nexport const webhooksRouter");
    expect(webhookFindings(await check(root))).toHaveLength(1);
    edit(root, ".skim-rules.yaml", "extraGuards: []", "extraGuards: ['withLock\\(']");
    expect(webhookFindings(await check(root))).toEqual([]);
  });

  test("non-idempotent writes reached through wrappers are found, with the full call path", async () => {
    const root = copyFixture();
    edit(root, "src/routes/webhooks.ts", 'import { prisma } from "../db";', 'import { prisma, saveOrder } from "../db";');
    edit(root, "src/routes/webhooks.ts", "  const event = req.body as StripeEvent;\n  const refund", "  const event = req.body as StripeEvent;\n  await saveOrder({ id: event.id, customerId: \"c\", totalCents: 0 });\n  const refund");
    const f = (await check(root)).find((x) => x.location.file === "src/db.ts")!;
    expect(f.ruleId).toBe("idempotency");
    const path = (f.evidence as { path: { target: string; at: string }[] }).path;
    expect(path).toEqual([
      expect.objectContaining({ target: "src/routes/webhooks.ts:handleRefund", at: "src/routes/webhooks.ts:23" }),
      expect.objectContaining({ target: "src/db.ts:saveOrder", at: "src/db.ts:8" }),
    ]);
  });
});

describe("rules config", () => {
  test("layer rule flags a lower layer importing a higher one", async () => {
    const root = copyFixture();
    edit(root, "src/domain/pricing.ts", 'import { toCents } from "../util/money";', 'import { toCents } from "../util/money";\nimport { saveOrder } from "../db";\nexport const persist = saveOrder;');
    const layers = (await check(root)).filter((f) => f.ruleId === "layers");
    expect(summary(layers)).toEqual(["layers src/domain/pricing.ts:2"]);
    expect(layers[0]!.message).toContain("higher layer infra");
  });

  test("a cycle closed only by a type-only import is reported", async () => {
    const root = copyFixture();
    edit(root, "src/util/format.ts", 'import { CURRENCY } from "./money";', 'import type { Money } from "./money";\nexport type Amount = Money;\nconst CURRENCY = "EUR";');
    edit(root, "src/util/money.ts", 'export const CURRENCY = "EUR";', 'export const CURRENCY = "EUR";\nexport type Money = number;');
    expect(summary((await check(root)).filter((f) => f.ruleId === "no-circular"))).toEqual(["no-circular src/util/format.ts:1"]);
  });

  test("invalid config fails with the offending path", async () => {
    const root = copyFixture();
    writeFileSync(join(root, ".skim-rules.yaml"), "forbidden:\n  - name: x\n    from: { path: '(' }\n    to: { path: a, package: b }\n");
    expect(() => loadRulesConfig(root)).toThrow(/forbidden\.0\.from\.path: invalid regular expression/);
  });

  test("without a config file, cycles, idempotency and the unused rules are still checked", async () => {
    const root = copyFixture();
    rmSync(join(root, ".skim-rules.yaml"));
    expect(summary(await check(root))).toEqual([
      "idempotency src/consumers/payment.ts:10",
      "idempotency src/routes/webhooks.ts:16",
      "no-circular src/util/format.ts:1",
      "unused:export src/clients/notify.ts:1",
      "unused:export src/clients/notify.ts:5",
      "unused:export src/domain/pricing.ts:11",
      "unused:file src/ui/view.ts:1",
    ]);
  });
});
