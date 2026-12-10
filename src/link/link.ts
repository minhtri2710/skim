import { readFileSync } from "node:fs";
import { routeKey, type EdgeFact, type EffectFact, type EntryPointFact, type RouteFact, type ServiceFact } from "../model.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import { readCatalog, type Catalog } from "./catalog.ts";
import { declaredRoutes, isApiSpec } from "./openapi.ts";
import { discoverServices, serviceOf } from "./services.ts";
import { matchPath, normalizePath, parseHttpTarget, type HttpTarget } from "./urls.ts";

/** Hosts that name a service inside the deployment: no dot, or a cluster/internal suffix. */
const INTERNAL_HOST = /^(localhost|127\.0\.0\.1|\[::1\]|[\w-]+|[\w.-]+\.(internal|local|svc|cluster\.local|lan))(:\d+)?$/;
/** Prefixes skim puts on queue topics of consumers (entry point details). */
const TOPIC_PREFIX = /^(kafka|amqp|bullmq|sqs|nest|celery):/;

export interface Links {
  services: ServiceFact[];
  routes: RouteFact[];
  edges: EdgeFact[];
  /** API documents and catalog files that could not be used, as caveats. */
  warnings: string[];
}

/**
 * How a call's host was resolved: wildcard (not a literal, e.g. an env var), configured (skim.workspace.yaml
 * services), named (an internal host whose first label is a service name, "payments:8000"), internal (an
 * internal-looking host naming no service), external (a public host: no workspace route serves it).
 */
type HostMatch = "wildcard" | "configured" | "named" | "internal" | "external";

interface HttpCall {
  effect: EffectFact;
  service: string;
  method: string | null;
  target: HttpTarget;
  /** Services the host resolves to; null when any service may serve it. */
  hostServices: string[] | null;
  host: HostMatch;
}

/** Topics of a consumer entry point detail or queue effect target: prefix removed, comma lists split. */
export function topicsOf(text: string): string[] {
  return text
    .replace(TOPIC_PREFIX, "")
    .split(",")
    .map((t) => t.trim())
    .filter((t) => t !== "" && t !== "?" && !/[\s()${}]/.test(t));
}

/** Routes served in code: HTTP and webhook entry points whose detail is "METHOD /path". */
function codeRoutes(entries: readonly EntryPointFact[], services: readonly ServiceFact[]): RouteFact[] {
  return entries.flatMap((e): RouteFact[] => {
    if (e.kind !== "http" && e.kind !== "webhook") return [];
    const m = /^([A-Z]+) (\/\S*)$/.exec(e.detail);
    if (!m) return [];
    const file = e.symbolId.slice(0, e.symbolId.indexOf("#"));
    return [{ service: serviceOf(services, file).name, method: m[1]!, path: normalizePath(m[2]!), handlerId: e.symbolId, api: "", deprecated: false, schemaHash: "", provenance: e.provenance }];
  });
}

/** Outbound HTTP calls with a static path, their method, and the services their host can mean. */
export function httpCalls(store: Store, ws: Workspace, services: readonly ServiceFact[]): HttpCall[] {
  const hosts = new Map<string, string>();
  for (const [service, list] of Object.entries(ws.serviceHosts)) {
    if (!services.some((s) => s.name === service)) {
      throw new Error(`skim.workspace.yaml: services.${service} names no service; services are ${services.map((s) => s.name).join(", ")}`);
    }
    for (const h of list) hosts.set(h.toLowerCase(), service);
  }
  return store.listEffects().flatMap((effect): HttpCall[] => {
    if (effect.kind !== "http-out") return [];
    const target = parseHttpTarget(effect.target);
    if (!target) return [];
    const file = effect.symbolId.slice(0, effect.symbolId.indexOf("#"));
    const [hostServices, host] = resolveHost(target.host, hosts, services);
    return [{ effect, service: serviceOf(services, file).name, method: effect.operation === "request" ? null : effect.operation.toUpperCase(), target, hostServices, host }];
  });
}

function resolveHost(host: string | null, configured: ReadonlyMap<string, string>, services: readonly ServiceFact[]): [string[] | null, HostMatch] {
  if (host === null) return [null, "wildcard"];
  const svc = configured.get(host) ?? configured.get(host.replace(/:\d+$/, ""));
  if (svc !== undefined) return [[svc], "configured"];
  if (!INTERNAL_HOST.test(host)) return [[], "external"];
  const label = host.split(/[.:]/)[0]!;
  return services.some((s) => s.name === label) ? [[label], "named"] : [null, "internal"];
}

/** The routes a call can reach, most specific path first: every route tied at the best literal-segment count. */
export function matchRoutes(call: HttpCall, routes: readonly RouteFact[]): RouteFact[] {
  let best = -1;
  let out: RouteFact[] = [];
  for (const r of routes) {
    if (call.hostServices !== null && !call.hostServices.includes(r.service)) continue;
    if (call.method !== null && r.method !== call.method && r.method !== "ALL") continue;
    const score = matchPath(r.path, call.target.path);
    if (score < 0 || score < best) continue;
    if (score > best) out = [];
    best = score;
    out.push(r);
  }
  return out;
}

/** Confidence of a call-to-route link: lower when the host or method is not literal, split across ties. */
function linkConfidence(call: HttpCall, keys: number): number {
  const host = { configured: 1, named: 0.9, wildcard: 0.8, internal: 0.6, external: 0 }[call.host];
  const method = call.method === null ? 0.7 : 1;
  return Math.round((host * method * 100) / keys) / 100;
}

function line(effect: EffectFact) {
  return { file: effect.symbolId.slice(0, effect.symbolId.indexOf("#")), startLine: effect.callSite.startLine, endLine: effect.callSite.endLine };
}

/** Queue consumers by topic: entry points (handler symbols) and queue-consume effects of symbols that register none. */
export function consumersByTopic(store: Store): Map<string, { id: string; file: string; line: number; source: EdgeFact["provenance"]["source"] }[]> {
  const out = new Map<string, { id: string; file: string; line: number; source: EdgeFact["provenance"]["source"] }[]>();
  const add = (topic: string, c: { id: string; file: string; line: number; source: EdgeFact["provenance"]["source"] }) => {
    const list = out.get(topic) ?? [];
    if (!list.some((x) => x.id === c.id)) list.push(c);
    out.set(topic, list);
  };
  for (const e of store.listEntryPoints()) {
    if (e.kind !== "queue") continue;
    for (const t of topicsOf(e.detail)) add(t, { id: e.symbolId, file: e.provenance.file, line: e.provenance.startLine, source: e.provenance.source });
  }
  // a symbol registering a consumer entry point has its topic there; its consume effect names only the client
  const registering = new Set([...store.listEdges("consumes-queue").map((e) => e.fromId), ...store.listEntryPoints().filter((e) => e.kind === "queue").map((e) => e.symbolId)]);
  for (const e of store.listEffects()) {
    if (e.kind !== "queue-consume" || registering.has(e.symbolId)) continue;
    for (const t of topicsOf(e.target)) add(t, { id: e.symbolId, ...line(e), line: e.callSite.startLine, source: e.provenance.source });
  }
  return out;
}

/**
 * Routes declared by OpenAPI documents: each Backstage API entity's definition, served by the service whose
 * Component provides the API (else the service owning the definition), and every other file named like an
 * OpenAPI document, served by the service owning it.
 */
function declaredRoutesOf(ws: Workspace, files: readonly string[], catalog: Catalog, services: readonly ServiceFact[], warn: (m: string) => void): RouteFact[] {
  const parse = (file: string, read: () => string, service: string, api: string, lineOffset: number): RouteFact[] => {
    try {
      return declaredRoutes(file, read(), service, { api, lineOffset });
    } catch (err) {
      warn(`API document skipped: ${err instanceof Error ? err.message : String(err)}`);
      return [];
    }
  };
  const byEntity = new Set<string>();
  const out: RouteFact[] = [];
  for (const api of [...catalog.apis.values()].sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const def = api.definition;
    if (def === null) continue;
    if (def.file !== api.provenance.file) byEntity.add(def.file);
    const providers = services.filter((s) => s.component?.providesApis.includes(api.name));
    if (providers.length > 1) warn(`catalog: API ${api.name} is provided by ${providers.map((s) => s.name).join(", ")}; its routes are attributed to ${providers[0]!.name}`);
    const service = providers[0]?.name ?? serviceOf(services, def.file).name;
    out.push(...parse(def.file, () => def.text, service, api.name, def.lineOffset));
  }
  for (const file of files.filter((f) => isApiSpec(f) && !byEntity.has(f))) out.push(...parse(file, () => readFileSync(ws.absPath(file), "utf8"), serviceOf(services, file).name, "", 0));
  return out;
}

/** "; api payments-api (owner group:payments)" for a route an API entity declares, "" otherwise. */
function apiNote(matched: readonly RouteFact[], services: readonly ServiceFact[]): string {
  const apis = [...new Set(matched.map((r) => r.api).filter((a) => a !== ""))].sort();
  if (apis.length === 0) return "";
  const owners = [...new Set(matched.filter((r) => r.api !== "").map((r) => services.find((s) => s.name === r.service)?.component?.owner ?? "").filter((o) => o !== ""))].sort();
  return `; api ${apis.join(", ")}${owners.length > 0 ? ` (owner ${owners.join(", ")})` : ""}`;
}

/**
 * Services, routes (code and OpenAPI) and the edges linking them: calls-route from an http-out call site to
 * the route key it matches, publishes-to from a queue publisher to each consumer of the topic. Backstage
 * catalog-info.yaml files name services and their owners, and their API entities' definitions declare routes.
 */
export function buildLinks(ws: Workspace, store: Store, files: readonly string[]): Links {
  const catalog = readCatalog(ws, files);
  const warnings = [...catalog.warnings];
  const warn = (m: string) => warnings.push(m);
  const services = discoverServices(ws, files, catalog.components, warn);
  for (const s of services) {
    for (const name of [...(s.component?.providesApis ?? []), ...(s.component?.consumesApis ?? [])]) {
      if (!catalog.apis.has(name)) warn(`catalog: ${s.component!.provenance.file}: Component ${s.name} names API ${name}, which no catalog-info.yaml declares`);
    }
  }
  const routes = [...codeRoutes(store.listEntryPoints(), services), ...declaredRoutesOf(ws, files, catalog, services, warn)];
  const edges: EdgeFact[] = [];
  for (const call of httpCalls(store, ws, services)) {
    const matched = matchRoutes(call, routes);
    const keys = [...new Set(matched.map(routeKey))].sort();
    const loc = line(call.effect);
    for (const key of keys) {
      const viaCode = matched.some((r) => routeKey(r) === key && r.handlerId !== "");
      edges.push({
        fromId: call.effect.symbolId,
        toId: key,
        kind: "calls-route",
        provenance: {
          source: viaCode ? call.effect.provenance.source : "declaration",
          ...loc,
          confidence: linkConfidence(call, keys.length),
          detail: `${call.method ?? "?"} ${call.effect.target}${apiNote(matched.filter((r) => routeKey(r) === key), services)}`,
        },
      });
    }
  }
  const consumers = consumersByTopic(store);
  for (const e of store.listEffects()) {
    if (e.kind !== "queue-publish") continue;
    for (const topic of topicsOf(e.target)) {
      for (const c of consumers.get(topic) ?? []) {
        if (c.id === e.symbolId) continue;
        edges.push({ fromId: e.symbolId, toId: c.id, kind: "publishes-to", provenance: { source: e.provenance.source, ...line(e), confidence: 1, detail: topic } });
      }
    }
  }
  return { services, routes, edges, warnings };
}
