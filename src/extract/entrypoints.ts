import ts from "typescript";
import { moduleId, type EdgeFact, type EntryPointFact, type EntryPointKind } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { CallExtractor, CallSite, FileCalls } from "./calls.ts";
import { staticText } from "./catalog.ts";
import type { Project } from "./program.ts";
import { lineOf, type SymbolTable } from "./symbols.ts";

const ROUTE_PACKAGES = new Set(["express", "express-serve-static-core", "fastify", "hono", "koa-router", "@koa/router"]);
const ROUTE_METHODS = new Set(["get", "post", "put", "patch", "delete", "all", "head", "options"]);
const UNSAFE_METHODS = new Set(["POST", "PUT", "PATCH", "DELETE", "ALL"]);
const WEBHOOK_PATH = /webhook|callback|hook/i;
const NEXT_ROUTE_FILE = /(^|\/)app\/(.*\/)?route\.(ts|tsx|js|mjs)$/;
const NEXT_METHODS = new Set(["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]);

interface EntryPointFacts {
  entryPoints: EntryPointFact[];
  /** handles-route and consumes-queue edges from the registering symbol to the handler. */
  edges: EdgeFact[];
}

function isRetryable(kind: EntryPointKind, method: string | undefined, path: string): boolean {
  if (kind === "queue") return true;
  return method !== undefined && UNSAFE_METHODS.has(method) && WEBHOOK_PATH.test(path);
}

function property(obj: ts.Expression | undefined, name: string): ts.Expression | undefined {
  if (!obj || !ts.isObjectLiteralExpression(obj)) return undefined;
  for (const p of obj.properties) {
    if ((ts.isPropertyAssignment(p) || ts.isMethodDeclaration(p)) && (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name)) && p.name.text === name) {
      return ts.isPropertyAssignment(p) ? p.initializer : (p as unknown as ts.Expression);
    }
    if (ts.isShorthandPropertyAssignment(p) && p.name.text === name) return p.name;
  }
  return undefined;
}

function receiverText(call: ts.CallExpression | ts.NewExpression): string | undefined {
  const callee = call.expression;
  return ts.isPropertyAccessExpression(callee) ? callee.expression.getText() : undefined;
}

class EntryPointCollector {
  readonly entryPoints = new Map<string, EntryPointFact>();
  readonly edges = new Map<string, EdgeFact>();
  private readonly sf: ts.SourceFile;
  private readonly checker: ts.TypeChecker;

  constructor(
    project: Project,
    private readonly file: string,
    private readonly calls: FileCalls,
    private readonly extractor: CallExtractor,
    private readonly symbols: SymbolTable,
  ) {
    this.sf = project.sourceFile(file);
    this.checker = project.checker(file);
  }

  private text(expr: ts.Expression | undefined): string {
    if (!expr) return "?";
    return (staticText(expr, this.checker) ?? expr.getText()).replace(/\s+/g, " ");
  }

  /** Symbol id of a handler expression: an inline function or a reference to a project function. */
  private handlerId(expr: ts.Expression): string | undefined {
    if (ts.isArrowFunction(expr) || ts.isFunctionExpression(expr)) {
      return this.symbols.forFile(this.file).atDeclaration(expr.getStart(this.sf));
    }
    if (ts.isMethodDeclaration(expr)) return this.symbols.forFile(this.file).atDeclaration(expr.getStart(this.sf));
    if (ts.isIdentifier(expr) || ts.isPropertyAccessExpression(expr)) return this.extractor.projectSymbolOf(expr, this.checker);
    return undefined;
  }

  private add(
    registrar: string,
    handler: string,
    kind: EntryPointKind,
    retryable: boolean,
    detail: string,
    edgeKind: "handles-route" | "consumes-queue" | undefined,
    at: ts.Node,
    confidence = 1,
  ): void {
    const line = lineOf(this.sf, at.getStart(this.sf));
    const provenance = { source: "ast" as const, file: this.file, startLine: line, endLine: line, confidence, detail };
    const key = `${handler}|${kind}|${detail}`;
    if (!this.entryPoints.has(key)) this.entryPoints.set(key, { symbolId: handler, kind, retryable, detail, provenance });
    if (edgeKind) {
      const edgeKey = `${registrar}|${handler}|${edgeKind}|${line}`;
      if (!this.edges.has(edgeKey)) this.edges.set(edgeKey, { fromId: registrar, toId: handler, kind: edgeKind, provenance });
    }
  }

  private route(site: CallSite, method: string, path: string, handlers: readonly ts.Expression[]): void {
    const upper = method.toUpperCase();
    const kind: EntryPointKind = WEBHOOK_PATH.test(path) ? "webhook" : "http";
    for (const h of handlers) {
      const id = this.handlerId(h);
      if (id) this.add(site.fromId, id, kind, isRetryable(kind, upper, path), `${upper} ${path}`, "handles-route", site.node);
    }
  }

  private queue(site: CallSite, detail: string, handler: ts.Expression | undefined): void {
    const id = handler ? this.handlerId(handler) : site.fromId;
    if (id) this.add(site.fromId, id, "queue", true, detail, handler ? "consumes-queue" : undefined, site.node);
  }

  private kafkaTopic(site: CallSite): string {
    const recv = receiverText(site.node);
    for (const other of this.calls.calls) {
      if (other.fromId !== site.fromId || receiverText(other.node) !== recv) continue;
      if (!other.targets.some((t) => t.external?.member === "subscribe")) continue;
      const sub = other.node.arguments?.[0];
      const topic = property(sub, "topic") ?? property(sub, "topics");
      if (topic) return this.text(topic);
    }
    return "?";
  }

  visitCall(site: CallSite): void {
    const args = site.node.arguments ?? [];
    for (const target of site.targets) {
      const ext = target.external;
      if (!ext) continue;
      const { pkg, member } = ext;
      if (ROUTE_PACKAGES.has(pkg) && ROUTE_METHODS.has(member) && ts.isCallExpression(site.node)) {
        const path = staticText(args[0], this.checker);
        if (path !== undefined) this.route(site, member, path, args.slice(1));
      } else if (ROUTE_PACKAGES.has(pkg) && member === "route" && args.length === 1) {
        const opts = args[0];
        const handler = property(opts, "handler");
        const methods = property(opts, "method");
        const list = methods && ts.isArrayLiteralExpression(methods) ? [...methods.elements] : methods ? [methods] : [];
        for (const m of list) this.route(site, this.text(m), this.text(property(opts, "url") ?? property(opts, "path")), handler ? [handler] : []);
      } else if ((pkg === "kafkajs" || pkg === "kafka-lite") && member === "run") {
        const handler = property(args[0], "eachMessage") ?? property(args[0], "eachBatch");
        this.queue(site, `kafka:${this.kafkaTopic(site)}`, handler);
      } else if (pkg === "amqplib" && member === "consume") {
        this.queue(site, `amqp:${this.text(args[0])}`, args[1]);
      } else if (pkg === "bullmq" && member === "Worker") {
        this.queue(site, `bullmq:${this.text(args[0])}`, args[1]);
      } else if (pkg === "sqs-consumer" && member === "create") {
        this.queue(site, `sqs:${this.text(property(args[0], "queueUrl"))}`, property(args[0], "handleMessage") ?? property(args[0], "handleMessageBatch"));
      } else if (pkg === "@smithy/smithy-client" || pkg === "@aws-sdk/smithy-client" || pkg === "@aws-sdk/client-sqs") {
        const cmd = args[0];
        if (member === "send" && cmd && ts.isNewExpression(cmd) && this.extractor.externalOf(cmd.expression, this.checker)?.member === "ReceiveMessageCommand") {
          this.queue(site, `sqs:${this.text(property(cmd.arguments?.[0], "QueueUrl"))}`, undefined);
        }
      } else if (pkg === "global" || pkg === "node" || pkg === "bun-types") {
        if (member === "setInterval") this.cron(site, `interval:${this.text(args[1])}`, args[0]);
      } else if (pkg === "node-cron" && member === "schedule") {
        this.cron(site, `cron:${this.text(args[0])}`, args[1]);
      } else if (pkg === "cron" && (member === "CronJob" || member === "from")) {
        const opts = args.length === 1 ? args[0] : undefined;
        this.cron(site, `cron:${this.text(opts ? property(opts, "cronTime") : args[0])}`, opts ? property(opts, "onTick") : args[1]);
      }
    }
  }

  /** Inline cron callbacks are not symbols, so the registering symbol is the entry point. */
  private cron(site: CallSite, detail: string, handler: ts.Expression | undefined): void {
    const id = (handler && this.handlerId(handler)) ?? site.fromId;
    this.add(site.fromId, id, "cron", false, detail, undefined, site.node, id === site.fromId ? 0.7 : 1);
  }

  /** Next.js app router: exported GET/POST/... functions of app/**\/route.ts. */
  nextRoutes(): void {
    const match = NEXT_ROUTE_FILE.exec(this.file);
    if (!match) return;
    const segments = (match[2] ?? "").split("/").filter((s) => s !== "" && !/^\(.*\)$/.test(s));
    const path = `/${segments.join("/")}`;
    for (const s of this.symbols.forFile(this.file).symbols) {
      if (!s.exported || !NEXT_METHODS.has(s.name) || s.id !== `${this.file}#${s.name}`) continue;
      const kind: EntryPointKind = WEBHOOK_PATH.test(path) ? "webhook" : "http";
      const line = s.range.startLine;
      const provenance = { source: "ast" as const, file: this.file, startLine: line, endLine: line, confidence: 1, detail: `${s.name} ${path}` };
      this.entryPoints.set(`${s.id}|${kind}|${provenance.detail}`, {
        symbolId: s.id,
        kind,
        retryable: isRetryable(kind, s.name, path),
        detail: provenance.detail,
        provenance,
      });
      this.edges.set(`route|${s.id}`, { fromId: moduleId(this.file), toId: s.id, kind: "handles-route", provenance });
    }
  }
}

export function extractEntryPoints(
  project: Project,
  file: string,
  calls: FileCalls,
  extractor: CallExtractor,
  symbols: SymbolTable,
): EntryPointFacts {
  const c = new EntryPointCollector(project, file, calls, extractor, symbols);
  for (const site of calls.calls) c.visitCall(site);
  c.nextRoutes();
  return {
    entryPoints: sortBy([...c.entryPoints.values()], (e) => [e.symbolId, e.kind, e.detail]),
    edges: sortBy([...c.edges.values()], (e) => [e.fromId, e.toId, e.kind, e.provenance.startLine]),
  };
}
