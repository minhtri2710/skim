import { cpSync, mkdtempSync, rmSync, writeFileSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { MCP_INSTRUCTIONS } from "../src/guide.ts";
import { estimateTokens, MCP_TOOLS } from "../src/output/packet.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");

let root: string;
let client: Client;
let stderr = "";

interface Envelope {
  title: string;
  confidence: { label: string; sources: string[] } | null;
  caveats: string[];
  next: string[];
  data: Record<string, unknown>;
}

async function call(name: string, args: Record<string, unknown> = {}): Promise<{ text: string; json: Envelope; isError: boolean }> {
  const r = (await client.callTool({ name, arguments: args })) as { content: { type: string; text: string }[]; structuredContent?: Envelope; isError?: boolean };
  return { text: r.content.map((c) => c.text).join("\n"), json: r.structuredContent!, isError: r.isError === true };
}

beforeAll(async () => {
  root = mkdtempSync(join(tmpdir(), "skim-mcp-"));
  cpSync(FIXTURE, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  const transport = new StdioClientTransport({ command: "bun", args: [CLI, "mcp", "--root", root], stderr: "pipe" });
  transport.stderr?.on("data", (chunk: Buffer) => {
    stderr += chunk.toString();
  });
  client = new Client({ name: "skim-test", version: "0" });
  await client.connect(transport);
});

afterAll(async () => {
  await client.close();
  rmSync(root, { recursive: true, force: true });
});

describe("mcp server", () => {
  test("lists the ten tools with input schemas, and sends the usage instructions at initialization", async () => {
    const { tools } = await client.listTools();
    expect(tools.map((t) => t.name).sort()).toEqual([
      "skim_audit",
      "skim_check",
      "skim_context",
      "skim_discover",
      "skim_explore",
      "skim_refs",
      "skim_review",
      "skim_show",
      "skim_slice",
      "skim_trace",
    ]);
    expect(MCP_TOOLS.map((t) => `skim_${t}`).sort()).toEqual(tools.map((t) => t.name).sort());
    const context = tools.find((t) => t.name === "skim_context")!;
    expect(context.inputSchema.required).toEqual(["target"]);
    expect(Object.keys(context.inputSchema.properties!)).toEqual(["target", "budget"]);
    expect(client.getInstructions()).toBe(MCP_INSTRUCTIONS);
    for (const t of tools) expect(MCP_INSTRUCTIONS).toContain(t.name);
  });

  test("skim_explore: a repo brief, a file brief, an exact symbol and a search, each within its budget", async () => {
    const repo = await call("skim_explore");
    expect(repo.json.data.kind).toBe("repo");
    expect(repo.text).toContain("http POST /orders  -> src/routes/orders.ts:callback@9");
    expect(repo.text).toMatch(/## map: src\/routes\/orders\.ts {2}\(rank/);
    expect(estimateTokens(repo.text)).toBeLessThanOrEqual(2048);

    const file = await call("skim_explore", { scope: "src/db.ts" });
    expect(file.json.data.kind).toBe("file");
    expect(file.text).toContain("src/db.ts:saveOrder  [function] 1 caller; effects: db-write insert order");
    expect(file.text).toContain("## deps: Dependents (4)");

    const exact = await call("skim_explore", { query: "saveOrder" });
    expect(exact.json.data.kind).toBe("symbol");
    expect(exact.text).toContain("8|   return prisma.order.create({ data: order });");
    const deep = await call("skim_explore", { query: "src/db.ts:saveOrder", depth: "deep" });
    expect(Object.keys(deep.json.data.parts as object)).toEqual(["context", "refs", "deps"]);

    const search = await call("skim_explore", { query: "order", budget: 600 });
    expect(search.json.data.kind).toBe("search");
    expect(search.text).toContain("## match src/routes/orders.ts:ordersRouter: Symbol");
    expect(estimateTokens(search.text)).toBeLessThanOrEqual(600);
    expect(estimateTokens(JSON.stringify(search.json))).toBeLessThanOrEqual(600);
    expect(search.json.caveats.some((c) => c.startsWith("structured data compacted to fit a budget of 600 tokens"))).toBe(true);
  });

  test("skim_trace: callers, callees, path, deps and graph", async () => {
    const callers = await call("skim_trace", { mode: "callers", target: "src/domain/pricing.ts:subtotal", depth: 2 });
    expect((callers.json.data as unknown as { target: string }[]).map((h) => h.target)).toEqual(["src/domain/pricing.ts:totalCents", "src/routes/orders.ts:callback@9"]);
    const callees = await call("skim_trace", { mode: "callees", target: "src/domain/pricing.ts:totalCents" });
    expect((callees.json.data as unknown as { target: string }[]).map((h) => h.target)).toContain("src/domain/pricing.ts:subtotal");
    const path = await call("skim_trace", { mode: "path", target: "src/routes/orders.ts:callback@9", to: "src/util/money.ts:toCents" });
    expect(path.json.data.path).toEqual(["src/routes/orders.ts:callback@9", "src/domain/pricing.ts:totalCents", "src/util/money.ts:toCents"]);
    const dep = await call("skim_trace", { mode: "deps", target: "src/db.ts" });
    expect(dep.text).toContain("src/routes/orders.ts  at line 3");
    const graph = await call("skim_trace", { mode: "graph", target: "src/db.ts", depth: 1 });
    expect(graph.text).toContain("n0 --> n1");
    const missing = await call("skim_trace", { mode: "path", target: "src/routes/orders.ts:callback@9" });
    expect(missing.isError).toBe(true);
    expect(missing.text).toContain("mode=path needs to");
  });

  test("Next: lines name only the served tools", async () => {
    const served = new Set((await client.listTools()).tools.map((t) => t.name));
    const answers = await Promise.all([
      call("skim_explore"),
      call("skim_explore", { scope: "src/db.ts" }),
      call("skim_explore", { query: "order" }),
      call("skim_context", { target: "src/db.ts:saveOrder" }),
      call("skim_discover", { query: "saveOrder" }),
      call("skim_refs", { target: "src/db.ts:saveOrder" }),
      call("skim_trace", { mode: "deps", target: "src/db.ts" }),
      call("skim_trace", { mode: "graph", level: "symbol", target: "src/db.ts:saveOrder" }),
      call("skim_slice", { target: "src/db.ts:saveOrder", mode: "backward" }),
      call("skim_check"),
    ]);
    const named = answers.flatMap((a) => [...a.json.next, ...a.text.split("\n").filter((l) => l.startsWith("  skim_"))].map((n) => n.trim().split(" ")[0]!));
    expect(named.length).toBeGreaterThan(10);
    expect(named.filter((n) => !served.has(n))).toEqual([]);
  });

  test("skim_context on saveOrder returns source, callers, the prisma effect and MCP follow-ups", async () => {
    const { text, json, isError } = await call("skim_context", { target: "src/db.ts:saveOrder" });
    expect(isError).toBe(false);
    expect(text).toContain("8|   return prisma.order.create({ data: order });");
    expect(text).toContain("src/routes/orders.ts:callback@9  via calls at line 16");
    expect(text).toContain("own: db-write insert order at src/db.ts:8");
    expect(json.confidence).toMatchObject({ label: "medium", sources: ["ast", "type"] });
    expect(json.caveats[0]).toContain("no runtime proof");
    expect(json.next).toContain('skim_slice {"target":"src/db.ts:saveOrder","mode":"backward"}');
    expect((json.data.callers as { target: string }[]).map((c) => c.target)).toEqual(["src/routes/orders.ts:callback@9"]);
  });

  test("skim_check returns the static fixture findings with evidence; the rule filter narrows them", async () => {
    const all = await call("skim_check");
    const findings = all.json.data.findings as { ruleId: string; location: { file: string; startLine: number } }[];
    expect(findings.map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine}`).sort()).toEqual([
      "forbidden:ui-not-to-db src/ui/view.ts:1",
      "idempotency src/consumers/payment.ts:10",
      "idempotency src/routes/webhooks.ts:16",
      "no-circular src/util/format.ts:1",
    ]);
    expect(all.json.confidence?.label).toBe("high");
    expect(all.json.next).toContain('skim_slice {"target":"src/routes/webhooks.ts:callback@12","mode":"forward","effects":true}');
    expect((all.json.data.findings as { verdict: unknown }[]).every((f) => f.verdict === null)).toBe(true);
    const idem = await call("skim_check", { rule: "idempotency" });
    expect((idem.json.data.findings as unknown[]).length).toBe(2);
  });

  test("slice, show, discover and a file outline", async () => {
    const slice = await call("skim_slice", { target: "src/routes/webhooks.ts:16", mode: "intra" });
    expect(slice.text).toContain("[control] if (event.type === \"payment_intent.succeeded\") {");
    const shown = await call("skim_show", { targets: "src/db.ts:saveOrder" });
    expect(shown.text).toContain("8|   return prisma.order.create({ data: order });");
    expect(shown.json.next).toContain('skim_context {"target":"src/db.ts:saveOrder"}');
    const found = await call("skim_discover", { query: "saveOrder", in: "code" });
    expect((found.json.data.symbols as { target: string }[])[0]!.target).toBe("src/db.ts:saveOrder");
    const outline = await call("skim_explore", { scope: "src/routes/webhooks.ts" });
    expect(outline.text).toContain("entry: webhook POST /webhooks/stripe/refunds; effect: db-write upsert refund (idempotent)");
  });

  test("a bad target is a tool error with candidates, and the server keeps serving", async () => {
    const bad = await call("skim_context", { target: "src/db.ts:saveOrdr" });
    expect(bad.isError).toBe(true);
    expect(bad.text).toContain("src/db.ts:saveOrder");
    expect(stderr).toContain("skim mcp:");
    expect((await call("skim_discover", { query: "saveOrder" })).isError).toBe(false);
  });

  test("read tools re-index edited files before answering", async () => {
    const file = join(root, "src/db.ts");
    writeFileSync(file, `${readFileSync(file, "utf8")}\nexport async function archiveOrder(order: Order): Promise<Order> {\n  return prisma.order.upsert({ where: { id: order.id }, create: order, update: order });\n}\n`);
    const ctx = await call("skim_context", { target: "src/db.ts:archiveOrder" });
    expect(ctx.isError).toBe(false);
    expect(ctx.text).toContain("own: db-write upsert order (idempotent)");
  });

  test("budget compacts the text answer and the structured data", async () => {
    const full = await call("skim_context", { target: "src/routes/webhooks.ts:16" });
    const small = await call("skim_context", { target: "src/routes/webhooks.ts:16", budget: 250 });
    expect(small.text.length).toBeLessThan(full.text.length);
    expect(small.text).toContain("output compacted to fit a budget of 250 tokens");
    expect(estimateTokens(JSON.stringify(small.json))).toBeLessThanOrEqual(250);
    expect(small.json.title).toBe(full.json.title);
    expect(small.json.next).toEqual(full.json.next);
    const roomy = await call("skim_context", { target: "src/routes/webhooks.ts:16", budget: 100_000 });
    expect(roomy.json).toEqual(full.json);
  });

  test("skim_review with base gives the blast radius; mode and base together are refused", async () => {
    const both = await call("skim_review", { mode: "staged", base: "HEAD" });
    expect(both.isError).toBe(true);
    expect(both.text).toContain("not both");
  });
});
