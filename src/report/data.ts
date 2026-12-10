import type { BlastReport } from "../blast/blast.ts";
import { tryGit } from "../git.ts";
import { buildGraph } from "../graph/graph.ts";
import { serviceOf } from "../link/services.ts";
import type { EffectKind } from "../model.ts";
import { overview } from "../nav/overview.ts";
import { blast, check, type Session } from "../ops.ts";
import { ruleFamily } from "../rules/rule.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import { displayTarget, lineTarget } from "../slice/target.ts";

export interface ReportData {
  /** HEAD commit sha of the workspace root, or null outside git. */
  commit: string | null;
  projects: { name: string; owner: string; files: number; symbols: number; languages: { language: string; files: number; depth: string }[] }[];
  /** owner, system and lifecycle from the service's catalog-info.yaml Component ("" when not declared). */
  services: { name: string; dir: string; manifest: string; owner: string; system: string; lifecycle: string }[];
  /** Service-level links: HTTP calls to routes and publishes to consumers, one per call site. */
  links: { kind: "calls-route" | "publishes-to"; fromService: string; toService: string; from: string; to: string; detail: string; at: string }[];
  modules: { nodes: { id: string; label: string }[]; edges: { from: string; to: string }[] };
  findings: {
    id: string;
    ruleId: string;
    family: string;
    severity: string;
    message: string;
    at: string;
    risk: number;
    reachable: boolean;
    owners: string[];
    triage: string;
  }[];
  entryPoints: { kind: string; detail: string; target: string; retryable: boolean; effects: { kind: EffectKind; operation: string; target: string; idempotent: boolean }[] }[];
  blast: BlastReport | null;
}

const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

/** Everything the report shows, from the current index; deterministic for the same index and repository. */
export async function reportData(session: Session, base: string | undefined): Promise<ReportData> {
  const { store, workspace: ws, graph } = session;
  const symbolsPerProject = new Map<string, number>();
  for (const s of store.listSymbols()) {
    if (s.kind === "module") continue;
    const p = ws.projectOf(s.file)?.name ?? "";
    symbolsPerProject.set(p, (symbolsPerProject.get(p) ?? 0) + 1);
  }
  const projects = overview(session, "").data.projects.map((p) => ({
    name: p.name,
    owner: p.owner,
    files: p.files,
    symbols: symbolsPerProject.get(p.name) ?? 0,
    languages: p.languages.map((l) => ({ language: l.language, files: l.files, depth: l.depth })),
  }));

  const services = store.listServices();
  const routeService = new Map(store.listRoutes().map((r) => [`route:${r.service} ${r.method} ${r.path}`, r.service]));
  const links: ReportData["links"] = [];
  for (const kind of ["calls-route", "publishes-to"] as const) {
    for (const e of store.listEdges(kind)) {
      const toService = kind === "calls-route" ? (routeService.get(e.toId) ?? e.toId.slice("route:".length).split(" ")[0]!) : serviceOf(services, e.toId.slice(0, e.toId.indexOf("#"))).name;
      links.push({
        kind,
        fromService: serviceOf(services, e.provenance.file).name,
        toService,
        from: displayTarget(e.fromId),
        to: kind === "calls-route" ? e.toId.slice("route:".length) : displayTarget(e.toId),
        detail: e.provenance.detail,
        at: lineTarget(e.provenance.file, e.provenance.startLine),
      });
    }
  }
  links.sort((a, b) => cmp(a.kind, b.kind) || cmp(a.fromService, b.fromService) || cmp(a.at, b.at) || cmp(a.to, b.to));

  const g = buildGraph(session, "module", undefined, 1);
  const findings = (await check(session, { hideRejected: false, all: true })).data.findings.map((f) => ({
    id: f.id,
    ruleId: f.ruleId,
    family: ruleFamily(f.ruleId),
    severity: f.severity,
    message: f.message,
    at: lineTarget(f.location.file, f.location.startLine),
    risk: f.risk,
    reachable: f.reachable,
    owners: f.owner?.owners ?? [],
    triage: f.triage?.status ?? "open",
  }));

  const entryPoints = store
    .listEntryPoints()
    .map((e) => {
      const effects = new Map<string, ReportData["entryPoints"][number]["effects"][number]>();
      for (const { effect } of graph.transitiveEffects(e.symbolId, DEFAULT_DEPTH)) {
        const s = { kind: effect.kind, operation: effect.operation, target: effect.target, idempotent: effect.idempotent };
        effects.set(JSON.stringify(s), s);
      }
      return { kind: e.kind, detail: e.detail, target: displayTarget(e.symbolId), retryable: e.retryable, effects: [...effects.keys()].sort().map((k) => effects.get(k)!) };
    })
    .sort((a, b) => cmp(a.target, b.target) || cmp(a.kind, b.kind) || cmp(a.detail, b.detail));

  return {
    commit: tryGit(ws.root, ["rev-parse", "--verify", "--quiet", "HEAD"]),
    projects,
    services: services.map((s) => ({ name: s.name, dir: s.dir, manifest: s.manifest, owner: s.component?.owner ?? "", system: s.component?.system ?? "", lifecycle: s.component?.lifecycle ?? "" })),
    links,
    modules: { nodes: g.nodes.map((n) => ({ id: n.id, label: n.label })), edges: g.edges.map((e) => ({ from: e.from, to: e.to })) },
    findings,
    entryPoints,
    blast: base === undefined ? null : (await blast(session, base, undefined)).data,
  };
}
