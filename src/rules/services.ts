import { findingId, routeKey, type FindingFact, type ServiceFact } from "../model.ts";
import { consumersByTopic, httpCalls, matchRoutes, topicsOf } from "../link/link.ts";
import { serviceOf } from "../link/services.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { Owners } from "./owners.ts";

const fileOf = (symbolId: string) => symbolId.slice(0, symbolId.indexOf("#"));

/**
 * Cross-service governance over the linked workspace: shared-database (a table written by two services),
 * unowned-service (no CODEOWNERS entry covers any of its files and its catalog-info.yaml Component names no owner,
 * when the repository has CODEOWNERS),
 * deprecated-api (a call to a route its OpenAPI document marks deprecated), unmatched-route-call (a call to a
 * known service that serves no route matching it) and orphan-topic (published and never consumed in a
 * workspace of several services, or the reverse).
 */
export function serviceFindings(ws: Workspace, store: Store, config: RulesConfig): FindingFact[] {
  const services = store.listServices();
  if (services.length === 0) return [];
  const out: FindingFact[] = [];
  const svc = (file: string) => serviceOf(services, file).name;

  if (config.sharedDatabase) {
    const writers = new Map<string, Map<string, { file: string; line: number; symbolId: string }>>();
    for (const e of store.listEffects()) {
      if (e.kind !== "db-write" || e.target === "?" || /\s/.test(e.target)) continue;
      const table = e.target.toLowerCase();
      const byService = writers.get(table) ?? new Map<string, { file: string; line: number; symbolId: string }>();
      const s = svc(fileOf(e.symbolId));
      if (!byService.has(s)) byService.set(s, { file: fileOf(e.symbolId), line: e.callSite.startLine, symbolId: e.symbolId });
      writers.set(table, byService);
    }
    for (const [table, byService] of [...writers].sort((a, b) => (a[0] < b[0] ? -1 : 1))) {
      if (byService.size < 2) continue;
      const sites = [...byService].sort((a, b) => (a[0] < b[0] ? -1 : 1));
      const [, first] = sites[0]!;
      const location = { file: first.file, startLine: first.line, endLine: first.line };
      out.push({
        id: findingId("shared-database", location, sites.map(([, w]) => w.symbolId)),
        ruleId: "shared-database",
        severity: config.sharedDatabase.severity,
        message: `table ${table} is written by ${sites.length} services: ${sites.map(([s, w]) => `${s} (${w.file}:${w.line})`).join(", ")}`,
        location,
        evidence: { table, writers: sites.map(([service, w]) => ({ service, file: w.file, line: w.line, symbol: w.symbolId })) },
      });
    }
  }

  if (config.unownedService) {
    const owners = new Owners(ws);
    if (owners.hasCodeowners) {
      const files = store.listFiles().map((f) => f.path);
      for (const s of services) {
        const own = files.filter((f) => svc(f) === s.name);
        if (own.length === 0 || s.component?.owner || own.some((f) => owners.declared(f) !== null)) continue;
        const location = { file: s.manifest || own[0]!, startLine: 1, endLine: 1 };
        out.push({
          id: findingId("unowned-service", location, [s.name]),
          ruleId: "unowned-service",
          severity: config.unownedService.severity,
          message: `service ${s.name} (${s.dir || "workspace root"}) has no CODEOWNERS entry for any of its ${own.length} files and no catalog-info.yaml owner`,
          location,
          evidence: { service: s.name, dir: s.dir, files: own.length },
        });
      }
    }
  }

  const routes = store.listRoutes();
  if (config.deprecatedApi) {
    const deprecated = new Map(routes.filter((r) => r.deprecated).map((r) => [routeKey(r), r]));
    for (const e of store.listEdges("calls-route")) {
      const r = deprecated.get(e.toId);
      if (!r) continue;
      const location = { file: e.provenance.file, startLine: e.provenance.startLine, endLine: e.provenance.endLine };
      out.push({
        id: findingId("deprecated-api", location, [e.fromId, e.toId]),
        ruleId: "deprecated-api",
        severity: config.deprecatedApi.severity,
        message: `calls ${r.method} ${r.path} of ${r.service}, deprecated in ${r.provenance.file}:${r.provenance.startLine}`,
        location,
        evidence: { caller: e.fromId, route: { service: r.service, method: r.method, urlPath: r.path, declaredAt: `${r.provenance.file}:${r.provenance.startLine}` }, provenance: e.provenance },
      });
    }
  }

  if (config.unmatchedRoute) {
    const served = new Set(routes.map((r) => r.service));
    for (const call of httpCalls(store, ws, services as ServiceFact[])) {
      const target = call.hostServices?.length === 1 ? call.hostServices[0]! : undefined;
      if (target === undefined || target === call.service || !served.has(target) || matchRoutes(call, routes).length > 0) continue;
      const file = fileOf(call.effect.symbolId);
      const location = { file, startLine: call.effect.callSite.startLine, endLine: call.effect.callSite.endLine };
      out.push({
        id: findingId("unmatched-route-call", location, [call.effect.symbolId]),
        ruleId: "unmatched-route-call",
        severity: config.unmatchedRoute.severity,
        message: `${call.method ?? "a request"} to ${call.target.path} on ${target} matches no route ${target} serves or declares`,
        location,
        evidence: { caller: call.effect.symbolId, target: call.effect.target, service: target, host: call.host, method: call.method, urlPath: call.target.path },
      });
    }
  }

  // with one service, the other end of every topic is outside the workspace
  if (config.orphanTopic && services.length > 1) {
    const consumers = consumersByTopic(store);
    const published = new Map<string, { file: string; line: number; symbolId: string }>();
    for (const e of store.listEffects()) {
      if (e.kind !== "queue-publish") continue;
      for (const t of topicsOf(e.target)) if (!published.has(t)) published.set(t, { file: fileOf(e.symbolId), line: e.callSite.startLine, symbolId: e.symbolId });
    }
    const orphan = (topic: string, at: { file: string; line: number; symbolId: string }, side: "published" | "consumed") => {
      const location = { file: at.file, startLine: at.line, endLine: at.line };
      out.push({
        id: findingId("orphan-topic", location, [at.symbolId, `topic:${topic}`]),
        ruleId: "orphan-topic",
        severity: config.orphanTopic!.severity,
        message: side === "published" ? `topic ${topic} is published but no service in the workspace consumes it` : `topic ${topic} is consumed but no service in the workspace publishes it`,
        location,
        evidence: { topic, side, symbol: at.symbolId },
      });
    };
    for (const [t, at] of [...published].sort((a, b) => (a[0] < b[0] ? -1 : 1))) if (!consumers.has(t)) orphan(t, at, "published");
    for (const [t, list] of [...consumers].sort((a, b) => (a[0] < b[0] ? -1 : 1))) {
      if (published.has(t)) continue;
      const c = list[0]!;
      orphan(t, { file: c.file, line: c.line, symbolId: c.id }, "consumed");
    }
  }
  return out;
}
