import ts from "typescript";
import { moduleId, type EdgeFact, type EntryPointFact, type EntryPointKind } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { CallExtractor, CallSite, FileCalls } from "./calls.ts";
import { matchEntries, type Catalog, type EntryMatch } from "../lang/catalog.ts";
import { languageOf, type Language } from "../lang/registry.ts";
import { staticText, tsArg } from "./catalog.ts";
import { routeEntry } from "./routes.ts";
import type { Project } from "./program.ts";
import { importedPackage } from "./modules.ts";
import { lineOf, type SymbolTable } from "./symbols.ts";

const ROUTE_PACKAGES = new Set(["express", "express-serve-static-core", "fastify", "hono", "koa-router", "@koa/router"]);
const ROUTE_METHODS = new Set(["get", "post", "put", "patch", "delete", "all", "head", "options"]);
const NEXT_ROUTE_FILE = /(^|\/)app\/(.*\/)?route\.(ts|tsx|js|mjs)$/;
const NEXT_METHODS = new Set(["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]);

interface EntryPointFacts {
  entryPoints: EntryPointFact[];
  /** handles-route and consumes-queue edges from the registering symbol to the handler. */
  edges: EdgeFact[];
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
  private readonly language: Language;

  constructor(
    project: Project,
    private readonly file: string,
    private readonly calls: FileCalls,
    private readonly extractor: CallExtractor,
    private readonly symbols: SymbolTable,
    private readonly catalog: Catalog,
  ) {
    this.sf = project.sourceFile(file);
    this.checker = project.checker(file);
    this.language = languageOf(file)!;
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

  private route(site: CallSite, method: string, path: string, handlers: readonly ts.Expression[], confidence: number): void {
    const r = routeEntry(method, path);
    for (const h of handlers) {
      const id = this.handlerId(h);
      if (id) this.add(site.fromId, id, r.kind, r.retryable, r.detail, "handles-route", site.node, confidence);
    }
  }

  private matched(registrar: string, handler: string, m: EntryMatch, at: ts.Node): void {
    const edgeKind = m.kind === "queue" ? "consumes-queue" : m.kind === "http" || m.kind === "webhook" ? "handles-route" : undefined;
    this.add(registrar, handler, m.kind, m.retryable, m.detail, handler === registrar ? undefined : edgeKind, at, handler === registrar ? 0.7 : 1);
  }

  /** Decorated class methods: NestJS controllers and message handlers, and custom decorator rules. */
  decorated(): void {
    const decoratorsOf = (node: ts.Node) =>
      (ts.canHaveDecorators(node) ? (ts.getDecorators(node) ?? []) : []).map((d) => {
        const call = ts.isCallExpression(d.expression) ? d.expression : undefined;
        const callee = call ? call.expression : d.expression;
        // the import names the framework even when tsconfig paths resolve it to project source (a monorepo of the framework)
        const pkg = importedPackage(callee, this.checker) ?? this.extractor.externalOf(callee, this.checker)?.pkg;
        return { node: d, name: callee.getText(), args: (call?.arguments ?? []).map((a) => tsArg(a, this.checker)), modules: pkg ? [pkg] : [] };
      });
    const visit = (node: ts.Node): void => {
      if (ts.isClassLike(node)) {
        const classDecorators = decoratorsOf(node);
        for (const member of node.members) {
          if (!ts.isMethodDeclaration(member) || !member.name || !ts.isIdentifier(member.name)) continue;
          const id = this.symbols.forFile(this.file).atDeclaration(member.getStart(this.sf));
          if (!id) continue;
          for (const d of decoratorsOf(member)) {
            const view = { language: this.language, name: d.name, args: d.args, modules: d.modules, classDecorators, target: member.name.text, on: "function" as const };
            for (const m of matchEntries(this.catalog, "decorator", view)) this.matched(moduleId(this.file), id, m, d.node);
          }
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(this.sf);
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

  /** Custom call entry points from .skim-rules.yaml through the shared matcher. */
  private customCall(site: CallSite, pkg: string): void {
    const args = site.node.arguments ?? [];
    const view = {
      language: this.language,
      name: site.node.expression.getText().replace(/\s+/g, ""),
      args: args.map((a) => tsArg(a, this.checker)),
      modules: [pkg],
      classDecorators: [],
      target: "",
      on: "call" as const,
    };
    for (const m of matchEntries(this.catalog, "call", view)) {
      const h = m.handler === undefined ? undefined : args.at(m.handler);
      this.matched(site.fromId, (h && this.handlerId(h)) ?? site.fromId, m, site.node);
    }
  }

  visitCall(site: CallSite): void {
    const args = site.node.arguments ?? [];
    for (const target of site.targets) {
      const ext = target.external;
      if (!ext) continue;
      const { pkg, member } = ext;
      this.customCall(site, pkg);
      if (ROUTE_PACKAGES.has(pkg) && ROUTE_METHODS.has(member) && ts.isCallExpression(site.node)) {
        const path = staticText(args[0], this.checker);
        if (path !== undefined) this.route(site, member, path, args.slice(1), target.confidence);
      } else if (ROUTE_PACKAGES.has(pkg) && member === "route" && args.length === 1) {
        const opts = args[0];
        const handler = property(opts, "handler");
        const methods = property(opts, "method");
        const list = methods && ts.isArrayLiteralExpression(methods) ? [...methods.elements] : methods ? [methods] : [];
        for (const m of list) this.route(site, this.text(m), this.text(property(opts, "url") ?? property(opts, "path")), handler ? [handler] : [], target.confidence);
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
      const r = routeEntry(s.name, path);
      const line = s.range.startLine;
      const provenance = { source: "ast" as const, file: this.file, startLine: line, endLine: line, confidence: 1, detail: r.detail };
      this.entryPoints.set(`${s.id}|${r.kind}|${r.detail}`, { symbolId: s.id, kind: r.kind, retryable: r.retryable, detail: r.detail, provenance });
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
  catalog: Catalog,
): EntryPointFacts {
  const c = new EntryPointCollector(project, file, calls, extractor, symbols, catalog);
  for (const site of calls.calls) c.visitCall(site);
  c.nextRoutes();
  c.decorated();
  return {
    entryPoints: sortBy([...c.entryPoints.values()], (e) => [e.symbolId, e.kind, e.detail]),
    edges: sortBy([...c.edges.values()], (e) => [e.fromId, e.toId, e.kind, e.provenance.startLine]),
  };
}
