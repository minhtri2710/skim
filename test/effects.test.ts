import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { CallExtractor } from "../src/extract/calls.ts";
import { classifySql } from "../src/extract/catalog.ts";
import { extractEffects } from "../src/extract/effects.ts";
import { extractEntryPoints } from "../src/extract/entrypoints.ts";
import { SymbolTable } from "../src/extract/symbols.ts";
import { compileCatalog } from "../src/lang/catalog.ts";
import { projectAt } from "./helpers.ts";

function analyze(root: string) {
  const project = projectAt(root);
  const symbols = new SymbolTable(project);
  const extractor = new CallExtractor(project, symbols);
  const catalog = compileCatalog({ effects: [], entryPoints: [] });
  return project.files.map((file) => {
    const calls = extractor.forFile(file);
    return {
      file,
      effects: extractEffects(project, file, calls, extractor, catalog),
      ...extractEntryPoints(project, file, calls, extractor, symbols, catalog),
    };
  });
}

const fixture = analyze(join(import.meta.dir, "fixtures", "app"));
const effects = fixture.flatMap((f) => f.effects);
const entries = fixture.flatMap((f) => f.entryPoints);
const effectsOf = (id: string) => effects.filter((e) => e.symbolId === id).map((e) => [e.kind, e.operation, e.idempotent, e.target]);

describe("fixture effects", () => {
  test("pure pricing logic has no effects", () => {
    expect(effects.filter((e) => e.symbolId.startsWith("src/domain/pricing.ts#"))).toEqual([]);
  });

  test("wrapper and handler writes are classified from typings", () => {
    expect(effectsOf("src/db.ts#saveOrder")).toEqual([["db-write", "insert", false, "order"]]);
    expect(effectsOf("src/db.ts#findOrder")).toEqual([["db-read", "select", true, "order"]]);
    expect(effectsOf("src/routes/webhooks.ts#callback@12")).toEqual([["db-write", "insert", false, "payment"]]);
    expect(effectsOf("src/routes/webhooks.ts#handleRefund")).toEqual([["db-write", "upsert", true, "refund"]]);
    expect(effectsOf("src/consumers/payment.ts#startPaymentConsumer.callback@8")).toEqual([["db-write", "insert", false, "ledger_entries"]]);
    expect(effectsOf("src/events.ts#publishOrderCreated")).toEqual([["queue-publish", "publish", false, "orders.created"]]);
    expect(effectsOf("src/clients/notify.ts#HttpNotifier.notify")).toEqual([
      ["http-out", "post", false, "${this.baseUrl}/customers/${customerId}/messages"],
    ]);
  });

  test("entry points with retryability and registration edges", () => {
    expect(entries.map((e) => [e.symbolId, e.kind, e.retryable, e.detail])).toEqual([
      ["src/consumers/payment.ts#startPaymentConsumer.callback@8", "queue", true, "kafka:payments.captured"],
      ["src/routes/orders.ts#callback@9", "http", false, "POST /orders"],
      ["src/routes/webhooks.ts#callback@12", "webhook", true, "POST /webhooks/stripe"],
      ["src/routes/webhooks.ts#handleRefund", "webhook", true, "POST /webhooks/stripe/refunds"],
    ]);
    const edges = fixture.flatMap((f) => f.edges).map((e) => [e.kind, e.fromId, e.toId, e.provenance.source]);
    expect(edges).toContainEqual(["handles-route", "src/routes/webhooks.ts#<module>", "src/routes/webhooks.ts#handleRefund", "ast"]);
    expect(edges).toContainEqual([
      "consumes-queue",
      "src/consumers/payment.ts#startPaymentConsumer",
      "src/consumers/payment.ts#startPaymentConsumer.callback@8",
      "ast",
    ]);
  });
});

describe("SQL classification", () => {
  test.each([
    ["SELECT * FROM orders WHERE id = $1", "db-read", "select", true, "orders"],
    ["insert into payments (id) values ($1)", "db-write", "insert", false, "payments"],
    ["INSERT INTO payments (id) VALUES ($1) ON CONFLICT (id) DO NOTHING", "db-write", "upsert", true, "payments"],
    ["INSERT IGNORE INTO payments (id) VALUES (?)", "db-write", "upsert", true, "payments"],
    ["INSERT INTO t (a) VALUES (?) ON DUPLICATE KEY UPDATE a = a", "db-write", "upsert", true, "t"],
    ["-- note\n UPDATE accounts SET balance = balance + $1", "db-write", "update", false, "accounts"],
    ["WITH x AS (SELECT 1) DELETE FROM sessions", "db-write", "delete", true, "sessions"],
  ])("%s", (sql, kind, operation, idempotent, target) => {
    expect(classifySql(sql)).toEqual({ kind, operation, idempotent, target } as ReturnType<typeof classifySql>);
  });
});

describe("catalog across packages", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-effects-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  write(
    "tsconfig.json",
    JSON.stringify({ compilerOptions: { strict: true, target: "ES2022", module: "ESNext", moduleResolution: "Bundler", lib: ["ES2022", "DOM"], types: [] }, include: ["src"] }),
  );
  write(
    "src/stubs.d.ts",
    `declare module "axios" { const axios: { post(url: string, body?: unknown): Promise<unknown>; get(url: string): Promise<unknown> }; export default axios; }
declare module "bullmq" {
  export class Queue { constructor(name: string); add(name: string, data: unknown, opts?: { jobId?: string }): Promise<void>; }
  export class Worker { constructor(name: string, fn: (job: unknown) => Promise<void>); }
}
declare module "@aws-sdk/client-sqs" {
  export class SQSClient { send(cmd: unknown): Promise<unknown>; }
  export class SendMessageCommand { constructor(input: { QueueUrl: string; MessageBody: string; MessageDeduplicationId?: string }); }
}
declare module "node:fs" { export function writeFileSync(path: string, data: string): void; export function appendFileSync(path: string, data: string): void; }
declare module "mongoose" { export interface Model { updateOne(f: object, u: object, o?: { upsert?: boolean }): Promise<void>; create(d: object): Promise<void>; } }
`,
  );
  write(
    "src/jobs.ts",
    `import axios from "axios";
import { Queue, Worker } from "bullmq";
import { SQSClient, SendMessageCommand } from "@aws-sdk/client-sqs";
import { appendFileSync, writeFileSync } from "node:fs";
import type { Model } from "mongoose";

const sqs = new SQSClient();
const emails = new Queue("emails");

export async function sync(users: Model) {
  await axios.post("https://api.example.com/sync");
  await axios.get("https://api.example.com/status");
  await emails.add("welcome", {}, { jobId: "u1" });
  await emails.add("digest", {});
  await sqs.send(new SendMessageCommand({ QueueUrl: "q-url", MessageBody: "x" }));
  writeFileSync("/tmp/out", "x");
  appendFileSync("/tmp/log", "x");
  await users.updateOne({ id: 1 }, { n: 1 }, { upsert: true });
  await users.create({ id: 1 });
}

export const worker = new Worker("emails", async () => {});
setInterval(() => void sync, 60000);
`,
  );
  write("src/app/api/hooks/stripe/route.ts", `export async function POST(req: Request) { return new Response(await req.text()); }\n`);
  const out = analyze(dir);
  const fx = out.flatMap((f) => f.effects).map((e) => [e.kind, e.operation, e.idempotent, e.target]);
  const eps = out.flatMap((f) => f.entryPoints).map((e) => [e.symbolId, e.kind, e.retryable, e.detail]);

  test("http, queue, aws command, fs and mongoose sinks", () => {
    expect(fx).toEqual([
      ["http-out", "post", false, "https://api.example.com/sync"],
      ["http-out", "get", true, "https://api.example.com/status"],
      ["queue-publish", "publish", true, "emails:welcome"],
      ["queue-publish", "publish", false, "emails:digest"],
      ["queue-publish", "publish", false, "q-url"],
      ["fs-write", "writeFile", true, "/tmp/out"],
      ["fs-write", "appendFile", false, "/tmp/log"],
      ["db-write", "upsert", true, "users"],
      ["db-write", "insert", false, "users"],
      ["queue-consume", "consume", true, "emails"],
    ]);
  });

  test("bullmq workers, intervals and Next.js route handlers are entry points", () => {
    expect(eps).toEqual([
      ["src/app/api/hooks/stripe/route.ts#POST", "webhook", true, "POST /api/hooks/stripe"],
      ["src/jobs.ts#<module>", "cron", false, "interval:60000"],
      ["src/jobs.ts#worker.callback@22", "queue", true, "bullmq:emails"],
    ]);
  });
});

describe("packages without installed declarations", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-untyped-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, "tsconfig.json"), JSON.stringify({ compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler", types: [] }, include: ["*.ts"] }));
  // no node_modules: every package call below has no declaration, so the import of the receiver names the package
  writeFileSync(
    join(dir, "server.ts"),
    `const express = require("express");
const { Pool } = require("pg");
import { exec } from "./local";

const pool = new Pool();
const app = express();
app.post("/hooks/pay", async (req: any) => {
  await pool.query("INSERT INTO pay (id) VALUES ($1)", [req.body.id]);
});
app.get("/local", () => exec("DELETE FROM x"));
`,
  );
  writeFileSync(join(dir, "local.ts"), "export const exec = (sql: string) => sql;\n");
  const out = analyze(dir);

  test("a route and a db write are attributed through require bindings at the syntax confidence", () => {
    expect(out.flatMap((f) => f.entryPoints).map((e) => [e.kind, e.detail, e.provenance.source, e.provenance.confidence])).toEqual([
      ["http", "GET /local", "ast", 0.85],
      ["webhook", "POST /hooks/pay", "ast", 0.85],
    ]);
    expect(out.flatMap((f) => f.effects).map((e) => [e.kind, e.operation, e.target, e.provenance.source, e.provenance.confidence])).toEqual([
      ["db-write", "insert", "pay", "ast", 0.85],
    ]);
  });
});

describe("NestJS controllers and message handlers", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-nest-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  write(
    "tsconfig.json",
    JSON.stringify({ compilerOptions: { strict: true, target: "ES2022", experimentalDecorators: true, types: [] }, include: ["src"] }),
  );
  write(
    "src/stubs.d.ts",
    `declare module "@nestjs/common" { export function Controller(prefix?: string): ClassDecorator; export function Post(path?: string): MethodDecorator; export function Get(path?: string): MethodDecorator; }
declare module "@nestjs/microservices" { export function EventPattern(pattern: string): MethodDecorator; export class ClientProxy { send(pattern: unknown, data: unknown): unknown; emit(pattern: unknown, data: unknown): unknown; } }
`,
  );
  write(
    "src/payments.controller.ts",
    `import { Controller, Get, Post } from "@nestjs/common";
import { ClientProxy, EventPattern } from "@nestjs/microservices";

@Controller("webhooks")
export class PaymentsController {
  constructor(private readonly client: ClientProxy) {}

  @Post("stripe")
  stripe() {
    this.client.emit("payment.captured", {});
  }

  @Get()
  list() {}

  @EventPattern("payment.captured")
  captured() {}
}
`,
  );
  const out = analyze(dir);
  const eps = out.flatMap((f) => f.entryPoints).map((e) => [e.symbolId, e.kind, e.retryable, e.detail]);

  test("ClientProxy emit publishes to the pattern its handler consumes", () => {
    expect(out.flatMap((f) => f.effects).map((e) => [e.symbolId, e.kind, e.target])).toEqual([["src/payments.controller.ts#PaymentsController.stripe", "queue-publish", "nest:payment.captured"]]);
  });

  test("route prefix from @Controller, retryable webhooks and event handlers", () => {
    expect(eps).toEqual([
      ["src/payments.controller.ts#PaymentsController.captured", "queue", true, "nest:payment.captured"],
      ["src/payments.controller.ts#PaymentsController.list", "webhook", false, "GET /webhooks"],
      ["src/payments.controller.ts#PaymentsController.stripe", "webhook", true, "POST /webhooks/stripe"],
    ]);
  });
});

describe("NestJS resolved through tsconfig paths to project source", () => {
  // the NestJS repository itself: @nestjs/common is a path alias of packages/common
  const dir = mkdtempSync(join(tmpdir(), "skim-nest-src-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  write(
    "tsconfig.json",
    JSON.stringify({ compilerOptions: { strict: true, target: "ES2022", experimentalDecorators: true, types: [], baseUrl: ".", paths: { "@nestjs/common": ["./packages/common"] } } }),
  );
  write("packages/common/index.ts", "export function Controller(prefix?: string): ClassDecorator { return () => { void prefix; }; }\nexport function Get(path?: string): MethodDecorator { return () => { void path; }; }\n");
  write("sample/cats.controller.ts", `import { Controller, Get } from "@nestjs/common";\n\n@Controller("cats")\nexport class CatsController {\n  @Get()\n  list() {}\n}\n`);

  test("decorators keep the package the import names", () => {
    expect(analyze(dir).flatMap((f) => f.entryPoints).map((e) => [e.symbolId, e.detail])).toEqual([["sample/cats.controller.ts#CatsController.list", "GET /cats"]]);
  });
});
