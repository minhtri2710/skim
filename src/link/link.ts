import { readFileSync } from "node:fs";
import { routeKey, type EdgeFact, type EffectFact, type EntryPointFact, type RouteFact, type ServiceFact } from "../model.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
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
  /** Spec files that could not be parsed; they declare no routes. */
  warnings: string[];
}

/**
 * How a call's host was resolved: wildcard (not a literal, e.g. an env var), configured (skim.workspace.yaml
 * services), named (an internal host whose first label is a service name, "payments:8000"), internal (an
 * internal-looking host naming no service), external (a public host: no workspace route serves it).
 */
export type HostMatch = "wildcard" | "configured" | "named" | "internal" | "external";

export interface HttpCall {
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
    return [{ service: serviceOf(services, file).name, method: m[1]!, path: normalizePath(m[2]!), handlerId: e.symbolId, deprecated: false, schemaHash: "", provenance: e.provenance }];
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
 * Services, routes (code and OpenAPI) and the edges linking them: calls-route from an http-out call site to
 * the route key it matches, publishes-to from a queue publisher to each consumer of the topic.
 */
export function buildLinks(ws: Workspace, store: Store, files: readonly string[]): Links {
  const services = discoverServices(ws, files);
  const warnings: string[] = [];
  const declared = files.filter(isApiSpec).flatMap((file) => {
    try {
      return declaredRoutes(file, readFileSync(ws.absPath(file), "utf8"), serviceOf(services, file).name);
    } catch (err) {
      warnings.push(err instanceof Error ? err.message : String(err));
      return [];
    }
  });
  const routes = [...codeRoutes(store.listEntryPoints(), services), ...declared];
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
          detail: `${call.method ?? "?"} ${call.effect.target}`,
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
