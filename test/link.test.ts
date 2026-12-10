import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { buildLinks } from "../src/link/link.ts";
import { declaredRoutes } from "../src/link/openapi.ts";
import { matchPath, normalizePath, parseHttpTarget } from "../src/link/urls.ts";
import { compare } from "../src/nav/compare.ts";
import { overview } from "../src/nav/overview.ts";
import { blast, check, indexPacket, Session } from "../src/ops.ts";
import { reportData } from "../src/report/data.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "workspace");
const CATALOG = join(import.meta.dir, "fixtures", "catalog");
const GIT_ENV = { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };
const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

function copy(fixture = FIXTURE): string {
  const root = mkdtempSync(join(tmpdir(), "skim-link-"));
  tmps.push(root);
  cpSync(fixture, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  return root;
}

function git(root: string, args: string[]): void {
  const r = Bun.spawnSync(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", ...args], { cwd: root, env: GIT_ENV, stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(r.stderr.toString());
}

async function session(root: string): Promise<Session> {
  const s = new Session(root, openDatabase(":memory:"));
  await s.refresh();
  return s;
}

describe("urls and OpenAPI", () => {
  test("http targets: literal hosts, env-var hosts as wildcard, path parameters normalized", () => {
    expect(parseHttpTarget("http://Payments.internal:8000/payments/${id}/refund?x=1")).toEqual({ host: "payments.internal:8000", path: "/payments/{}/refund" });
    expect(parseHttpTarget("${process.env.PAYMENTS_URL}/payments")).toEqual({ host: null, path: "/payments" });
    expect(parseHttpTarget("{base}/v1/items/{item_id}")).toEqual({ host: null, path: "/v1/items/{}" });
    expect(parseHttpTarget("url")).toBeNull();
    expect(normalizePath("/orders/:id/")).toBe("/orders/{}");
    expect(normalizePath("/items/<int:item_id>")).toBe("/items/{}");
    expect(matchPath("/payments/{}", "/payments/abc")).toBe(1);
    expect(matchPath("/payments/abc", "/payments/{}")).toBe(-1);
  });

  test("OpenAPI routes carry the base path, the deprecated flag, the spec line and a prose-insensitive contract hash", () => {
    const spec = readFileSync(join(FIXTURE, "payments", "openapi.yaml"), "utf8");
    const routes = declaredRoutes("payments/openapi.yaml", spec, "payments");
    expect(routes.map((r) => [r.method, r.path, r.deprecated, r.provenance.startLine, r.provenance.source])).toEqual([
      ["POST", "/payments", false, 7, "declaration"],
      ["POST", "/payments/{}/refund", true, 18, "declaration"],
    ]);
    const prose = declaredRoutes("x", spec.replace("summary: Create a payment", "summary: Make a payment"), "payments");
    expect(prose[0]!.schemaHash).toBe(routes[0]!.schemaHash);
    const changed = declaredRoutes("x", spec.replace("cents: { type: integer }", "cents: { type: string }"), "payments");
    expect(changed[0]!.schemaHash).not.toBe(routes[0]!.schemaHash);
    const swagger = declaredRoutes("s", "swagger: '2.0'\nbasePath: /api\npaths:\n  /x/{id}:\n    get: {}\n", "s");
    expect(swagger.map((r) => `${r.method} ${r.path}`)).toEqual(["GET /api/x/{}"]);
  });
});

describe("cross-service links", async () => {
  const root = copy();
  const s = await session(root);

  test("services come from the workspace projects with their manifests", () => {
    expect(s.store.listServices()).toEqual([
      { name: "orders", dir: "orders/", manifest: "orders/package.json", component: null },
      { name: "payments", dir: "payments/", manifest: "payments/pyproject.toml", component: null },
    ]);
  });

  test("the orders fetch to POST /payments links to the FastAPI handler's route; topics link producers to consumers", () => {
    const links = s.store.listEdges().filter((e) => e.kind === "calls-route" || e.kind === "publishes-to");
    expect(links.map((e) => [e.kind, e.fromId, e.toId, e.provenance.confidence, `${e.provenance.file}:${e.provenance.startLine}`])).toEqual([
      ["publishes-to", "orders/src/events.ts#publishOrderCreated", "payments/app/consumer.py#run", 1, "orders/src/events.ts:7"],
      ["calls-route", "orders/src/payments.ts#charge", "route:payments POST /payments", 0.8, "orders/src/payments.ts:5"],
      ["calls-route", "orders/src/payments.ts#refund", "route:payments POST /payments/{}/refund", 1, "orders/src/payments.ts:9"],
      ["publishes-to", "payments/app/main.py#create_payment", "orders/src/events.ts#startCaptureConsumer.callback@14", 1, "payments/app/main.py:14"],
    ]);
    const payments = s.store.listRoutes().filter((r) => r.path === "/payments");
    expect(payments.map((r) => [r.handlerId, r.provenance.source])).toEqual([
      ["payments/app/main.py#create_payment", "syntax"],
      ["", "declaration"],
    ]);
  });

  test("links are deterministic and do not enter the call graph", async () => {
    const again = await session(root);
    expect(JSON.stringify(again.store.dump())).toBe(JSON.stringify(s.store.dump()));
    expect(s.graph.neighbors("orders/src/payments.ts#charge", "callees")).toEqual([]);
  });

  test("governance: shared database, deprecated API, unmatched route call, orphan topic, unowned service", async () => {
    const p = await check(s, { hideRejected: false });
    const brief = p.data.findings.map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine}`).sort();
    expect(brief).toEqual([
      "deprecated-api orders/src/payments.ts:9",
      "orphan-topic payments/app/consumer.py:6",
      "shared-database orders/src/orders.ts:9",
      "unmatched-route-call orders/src/payments.ts:13",
      "unowned-service payments/pyproject.toml:1",
      "unused:export orders/src/payments.ts:12",
      "unused:export orders/src/payments.ts:8",
      "unused:file payments/app/consumer.py:1",
    ]);
    const shared = p.data.findings.find((f) => f.ruleId === "shared-database")!;
    expect(shared.message).toBe("table audit_log is written by 2 services: orders (orders/src/orders.ts:9), payments (payments/app/main.py:13)");
    expect(p.data.findings.find((f) => f.ruleId === "orphan-topic")!.message).toContain("refunds.requested is consumed but no service in the workspace publishes it");
  });

  test("a call to an unconfigured public host links nothing; services: names an unknown service fails", () => {
    const ws = loadWorkspace(root);
    expect(buildLinks(ws, s.store, []).edges.filter((e) => e.provenance.detail.includes("example.com"))).toEqual([]);
    writeFileSync(join(root, "skim.workspace.yaml"), readFileSync(join(root, "skim.workspace.yaml"), "utf8").replace("payments: [", "billing: ["));
    expect(() => buildLinks(loadWorkspace(root), s.store, s.store.listFiles().map((f) => f.path))).toThrow("services.billing names no service");
  });
});

describe("cross-service blast", () => {
  test("renaming the FastAPI route is BREAKING and names the orders call site", async () => {
    const root = copy();
    git(root, ["init", "-q"]);
    git(root, ["add", "-A"]);
    git(root, ["commit", "-qm", "base"]);
    const main = join(root, "payments", "app", "main.py");
    writeFileSync(main, readFileSync(main, "utf8").replace('@app.post("/payments")', '@app.post("/payments/create")'));
    const p = await blast(await session(root), "HEAD", undefined);
    expect(p.data.classification).toBe("BREAKING");
    expect(p.data.links.map((l) => [l.change, l.subject, l.consumers.map((c) => `${c.service} ${c.at}`)])).toEqual([
      ["route-removed", "payments POST /payments", ["orders orders/src/payments.ts:5"]],
    ]);
  });

  test("a changed OpenAPI contract, handler signature and topic are BREAKING for their consumers", async () => {
    const root = copy();
    git(root, ["init", "-q"]);
    git(root, ["add", "-A"]);
    git(root, ["commit", "-qm", "base"]);
    const spec = join(root, "payments", "openapi.yaml");
    writeFileSync(spec, readFileSync(spec, "utf8").replace("cents: { type: integer }", "cents: { type: string }"));
    const consumer = join(root, "payments", "app", "consumer.py");
    writeFileSync(consumer, readFileSync(consumer, "utf8").replace('"orders.created"', '"orders.placed"'));
    const main = join(root, "payments", "app", "main.py");
    writeFileSync(main, readFileSync(main, "utf8").replace("def create_payment(req: dict):", "def create_payment(req: dict, key: str):"));
    const p = await blast(await session(root), "HEAD", undefined);
    expect(p.data.classification).toBe("BREAKING");
    expect(p.data.links.map((l) => [l.change, l.subject, l.consumers.map((c) => `${c.service} ${c.at}`)])).toEqual([
      ["contract-changed", "payments POST /payments", ["orders orders/src/payments.ts:5"]],
      ["handler-changed", "payments POST /payments", ["orders orders/src/payments.ts:5"]],
      ["topic-unlinked", "topic orders.created", ["orders orders/src/events.ts:7"]],
    ]);
  });
});

describe("Backstage catalog", () => {
  test("Components name and own services; a $text API definition links the consumer's call with the API name and owner", async () => {
    const root = copy(CATALOG);
    const s = await session(root);
    expect(s.store.listServices().map((v) => [v.name, v.dir, v.component?.owner, v.component?.system, v.component?.lifecycle, v.component?.providesApis, v.component?.consumesApis, v.component?.provenance.source])).toEqual([
      ["checkout", "orders/", "group:orders-team", "shop", "production", ["orders-api"], ["payments-api"], "declaration"],
      ["payments-service", "payments/", "group:payments-team", "shop", "experimental", ["payments-api"], [], "declaration"],
    ]);
    expect(s.store.listRoutes().map((r) => [r.service, r.method, r.path, r.api, `${r.provenance.file}:${r.provenance.startLine}`, r.provenance.source])).toEqual([
      ["checkout", "POST", "/orders", "orders-api", "orders/catalog-info.yaml:25", "declaration"],
      ["payments-service", "POST", "/payments", "payments-api", "payments/api/payments.yaml:7", "declaration"],
    ]);
    expect(s.store.listEdges("calls-route").map((e) => [e.fromId, e.toId, e.provenance.detail])).toEqual([
      ["orders/app/client.py#charge", "route:payments-service POST /payments", "POST http://payments-service/payments; api payments-api (owner group:payments-team)"],
    ]);

    const o = overview(s, "");
    expect(o.data.projects.map((p) => [p.name, p.owner, p.services.map((v) => v.name)])).toEqual([
      ["orders", "group:orders-team", ["checkout"]],
      ["payments", "group:payments-team", ["payments-service"]],
    ]);
    expect(o.sections.map((x) => x.title)).toContain("payments: 3 files, owner group:payments-team");
    const c = compare(s, "orders/app/client.py:charge", "payments/app/main.py:create_payment").data;
    expect([c.a.service, c.a.owner, c.b.service, c.b.owner]).toEqual(["checkout", "group:orders-team", "payments-service", "group:payments-team"]);
    const r = await reportData(s, undefined);
    expect(r.projects.map((p) => [p.name, p.owner])).toEqual([["orders", "group:orders-team"], ["payments", "group:payments-team"]]);
    expect(r.services.map((v) => [v.name, v.owner, v.lifecycle])).toEqual([["checkout", "group:orders-team", "production"], ["payments-service", "group:payments-team", "experimental"]]);
    expect(r.links.map((l) => [l.fromService, l.toService])).toEqual([["checkout", "payments-service"]]);
  });

  test("a malformed catalog-info.yaml and an unreadable definition are caveats; indexing still succeeds", async () => {
    const root = copy(CATALOG);
    writeFileSync(join(root, "orders", "catalog-info.yaml"), "kind: Component\nmetadata: { name: [checkout\n");
    const spec = join(root, "payments", "catalog-info.yaml");
    writeFileSync(spec, readFileSync(spec, "utf8").replace("./api/payments.yaml", "./api/missing.yaml"));
    const s = new Session(root, openDatabase(":memory:"));
    const report = indexPacket(await s.refresh());
    expect(report.caveats).toEqual([
      expect.stringMatching(/^catalog: cannot parse orders\/catalog-info\.yaml: /),
      "catalog: payments/catalog-info.yaml: API payments-api definition $text ./api/missing.yaml names no indexed file (payments/api/missing.yaml)",
    ]);
    expect(s.store.listServices().map((v) => [v.name, v.component?.owner ?? null])).toEqual([["orders", null], ["payments-service", "group:payments-team"]]);
    // payments/api/payments.yaml is no longer an entity definition and its name is not an OpenAPI file name
    expect(s.store.listRoutes()).toEqual([]);
    expect(s.store.listFiles().map((f) => f.path)).toEqual(["orders/app/client.py", "payments/app/main.py"]);
  });

  test("a catalog owner counts as an owner for unowned-service", async () => {
    const root = copy(CATALOG);
    writeFileSync(join(root, "CODEOWNERS"), "/orders/ @org/orders\n");
    const s = await session(root);
    const unowned = () => check(s, { hideRejected: false }).then((p) => p.data.findings.filter((f) => f.ruleId === "unowned-service").map((f) => f.message));
    expect(await unowned()).toEqual([]);
    const spec = join(root, "payments", "catalog-info.yaml");
    writeFileSync(spec, readFileSync(spec, "utf8").replace("  owner: group:payments-team\n  system", "  system"));
    await s.refresh();
    expect(await unowned()).toEqual(["service payments-service (payments/) has no CODEOWNERS entry for any of its 1 files and no catalog-info.yaml owner"]);
  });
});

