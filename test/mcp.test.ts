import { cpSync, mkdtempSync, rmSync, writeFileSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { GUIDE } from "../src/guide.ts";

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
  test("lists every tool with input schemas", async () => {
    const { tools } = await client.listTools();
    expect(tools.map((t) => t.name).sort()).toEqual([
      "skim_audit",
      "skim_blast",
      "skim_callees",
      "skim_callers",
      "skim_check",
      "skim_compare",
      "skim_context",
      "skim_deps",
      "skim_discover",
      "skim_graph",
      "skim_guide",
      "skim_index",
      "skim_map",
      "skim_outline",
      "skim_overview",
      "skim_path",
      "skim_refs",
      "skim_review",
      "skim_show",
      "skim_slice",
      "skim_symbol_search",
    ]);
    const context = tools.find((t) => t.name === "skim_context")!;
    expect(context.inputSchema.required).toEqual(["target"]);
    expect(Object.keys(context.inputSchema.properties!)).toEqual(["target", "budget"]);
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

  test("graph tools: search, callers, path, slice and outline", async () => {
    const search = await call("skim_symbol_search", { query: "saveOrder" });
    expect(search.text).toContain("src/db.ts:saveOrder  [function, exported]");
    const callers = await call("skim_callers", { target: "src/domain/pricing.ts:subtotal", depth: 2 });
    expect((callers.json.data as unknown as { target: string }[]).map((h) => h.target)).toEqual(["src/domain/pricing.ts:totalCents", "src/routes/orders.ts:callback@9"]);
    const path = await call("skim_path", { from: "src/routes/orders.ts:callback@9", to: "src/util/money.ts:toCents" });
    expect(path.json.data.path).toEqual(["src/routes/orders.ts:callback@9", "src/domain/pricing.ts:totalCents", "src/util/money.ts:toCents"]);
    const slice = await call("skim_slice", { target: "src/routes/webhooks.ts:16", mode: "intra" });
    expect(slice.text).toContain("[control] if (event.type === \"payment_intent.succeeded\") {");
    const shown = await call("skim_show", { targets: "src/db.ts:saveOrder" });
    expect(shown.text).toContain("8|   return prisma.order.create({ data: order });");
    expect(shown.json.next).toContain('skim_context {"target":"src/db.ts:saveOrder"}');
    const found = await call("skim_discover", { query: "saveOrder", in: "code" });
    expect((found.json.data.symbols as { target: string }[])[0]!.target).toBe("src/db.ts:saveOrder");
    const outline = await call("skim_outline", { file: "src/routes/webhooks.ts" });
    expect(outline.text).toContain("entry: webhook POST /webhooks/stripe/refunds; effect: db-write upsert refund (idempotent)");
  });

  test("a bad target is a tool error with candidates, and the server keeps serving", async () => {
    const bad = await call("skim_context", { target: "src/db.ts:saveOrdr" });
    expect(bad.isError).toBe(true);
    expect(bad.text).toContain("src/db.ts:saveOrder");
    expect(stderr).toContain("skim mcp:");
    expect((await call("skim_guide")).text).toContain(GUIDE.split("\n")[0]!);
  });

  test("read tools re-index edited files before answering", async () => {
    const file = join(root, "src/db.ts");
    writeFileSync(file, `${readFileSync(file, "utf8")}\nexport async function archiveOrder(order: Order): Promise<Order> {\n  return prisma.order.upsert({ where: { id: order.id }, create: order, update: order });\n}\n`);
    const ctx = await call("skim_context", { target: "src/db.ts:archiveOrder" });
    expect(ctx.isError).toBe(false);
    expect(ctx.text).toContain("own: db-write upsert order (idempotent)");
  });

  test("budget compacts the text answer but not the structured data", async () => {
    const full = await call("skim_context", { target: "src/routes/webhooks.ts:16" });
    const small = await call("skim_context", { target: "src/routes/webhooks.ts:16", budget: 250 });
    expect(small.text.length).toBeLessThan(full.text.length);
    expect(small.text).toContain("output compacted to fit a budget of 250 tokens");
    expect(small.json).toEqual(full.json);
  });
});
