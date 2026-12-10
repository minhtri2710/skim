import { findingId, MODULE_NAME, type FindingFact } from "../model.ts";
import { stronglyConnectedComponents } from "../index/merkle.ts";
import type { Store } from "../store/db.ts";
import type { RulesConfig } from "./config.ts";
import { importEdges, importEvidence, location, type ImportEdge } from "./imports.ts";

/** Matcher of an import target rule: a path regex over project files, or a package regex over the whole name. */
function targetMatcher(to: { path?: string | undefined; package?: string | undefined }): (e: ImportEdge) => boolean {
  if (to.path !== undefined) {
    const re = new RegExp(to.path);
    return (e) => e.toFile !== undefined && re.test(e.toFile);
  }
  const re = new RegExp(`^(?:${to.package})$`);
  return (e) => e.toPackage !== undefined && re.test(e.toPackage);
}

/** Project files with an entry point or an import from another file, for orphan detection. */
function connectedFiles(store: Store, edges: readonly ImportEdge[]): Set<string> {
  const out = new Set<string>();
  for (const e of edges) {
    if (e.toFile === e.from) continue;
    out.add(e.from);
    if (e.toFile) out.add(e.toFile);
  }
  for (const ep of store.listEntryPoints()) out.add(ep.symbolId.slice(0, ep.symbolId.indexOf("#")));
  return out;
}

export function orphanFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (!config.orphans) return [];
  const entries = new RegExp(config.orphans.entries);
  const tests = new RegExp(config.testFiles);
  const connected = connectedFiles(store, importEdges(store));
  const analyzed = new Set(store.listSymbols().filter((s) => s.kind === "module").map((s) => s.file));
  return store
    .listFiles()
    .filter((f) => analyzed.has(f.path) && !connected.has(f.path) && !entries.test(f.path) && !tests.test(f.path))
    .map((f) => {
      const loc = { file: f.path, startLine: 1, endLine: 1 };
      return {
        id: findingId("orphans", loc, [`${f.path}#${MODULE_NAME}`]),
        ruleId: "orphans",
        severity: config.orphans!.severity,
        message: `${f.path} imports no project module or package, no module imports it, and it has no entry point`,
        location: loc,
        evidence: { file: f.path, language: f.language },
      };
    });
}

export function allowedFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (config.allowed.length === 0) return [];
  const rules = config.allowed.map((r) => ({ from: new RegExp(r.from.path), to: targetMatcher(r.to) }));
  return importEdges(store)
    .filter((e) => !rules.some((r) => r.from.test(e.from) && r.to(e)))
    .map((e) => {
      const loc = location(e);
      return {
        id: findingId("allowed", loc, [e.edge.fromId, e.edge.toId]),
        ruleId: "allowed",
        severity: config.allowedSeverity,
        message: `${e.from} imports ${e.toFile ?? e.toPackage}, which no allowed rule permits`,
        location: loc,
        evidence: { import: importEvidence(e) },
      };
    });
}

/** Shortest import chain (breadth-first, sorted neighbors; a direct import counts) from each matching source to each matching target. */
export function reachableFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (config.reachable.length === 0) return [];
  const edges = importEdges(store).filter((e) => e.toFile !== undefined && e.toFile !== e.from);
  const next = new Map<string, ImportEdge[]>();
  for (const e of edges) next.set(e.from, [...(next.get(e.from) ?? []), e]);
  for (const list of next.values()) list.sort((a, b) => (a.toFile! < b.toFile! ? -1 : a.toFile! > b.toFile! ? 1 : a.edge.provenance.startLine - b.edge.provenance.startLine));
  const files = store.listFiles().map((f) => f.path);
  const out: FindingFact[] = [];
  for (const rule of config.reachable) {
    const from = new RegExp(rule.from.path);
    const to = new RegExp(rule.to.path);
    for (const start of files.filter((f) => from.test(f))) {
      const via = new Map<string, ImportEdge | null>([[start, null]]);
      const queue = [start];
      const hits: string[] = [];
      while (queue.length > 0) {
        const cur = queue.shift()!;
        for (const e of next.get(cur) ?? []) {
          if (via.has(e.toFile!)) continue;
          via.set(e.toFile!, e);
          queue.push(e.toFile!);
          if (to.test(e.toFile!) && !from.test(e.toFile!)) hits.push(e.toFile!);
        }
      }
      for (const target of hits.sort()) {
        const chain: ImportEdge[] = [];
        for (let f = target; via.get(f); f = via.get(f)!.from) chain.unshift(via.get(f)!);
        const first = chain[0]!;
        const loc = location(first);
        const ruleId = `reachable:${rule.name}`;
        out.push({
          id: findingId(ruleId, loc, [`${start}#${MODULE_NAME}`, `${target}#${MODULE_NAME}`]),
          ruleId,
          severity: rule.severity,
          message: `${start} reaches ${target} through ${chain.length} imports, which rule "${rule.name}" forbids${rule.comment ? `: ${rule.comment}` : ""}`,
          location: loc,
          evidence: { rule: rule.name, chain: chain.map((e) => ({ from: e.from, to: e.toFile, line: e.edge.provenance.startLine })) },
        });
      }
    }
  }
  return out;
}

export function forbiddenFindings(store: Store, config: RulesConfig): FindingFact[] {
  const edges = importEdges(store);
  const out: FindingFact[] = [];
  for (const rule of config.forbidden) {
    const from = new RegExp(rule.from.path);
    const to = targetMatcher(rule.to);
    for (const e of edges) {
      if (!from.test(e.from) || !to(e)) continue;
      const ruleId = `forbidden:${rule.name}`;
      const loc = location(e);
      out.push({
        id: findingId(ruleId, loc, [e.edge.fromId, e.edge.toId]),
        ruleId,
        severity: rule.severity,
        message: `${e.from} imports ${e.toFile ?? e.toPackage}, which rule "${rule.name}" forbids${rule.comment ? `: ${rule.comment}` : ""}`,
        location: loc,
        evidence: { rule: rule.name, import: importEvidence(e) },
      });
    }
  }
  return out;
}

export function layerFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (config.layers.length === 0) return [];
  const patterns = config.layers.map((l) => ({ name: l.name, re: new RegExp(l.path) }));
  const layerOf = (file: string) => patterns.findIndex((p) => p.re.test(file));
  const out: FindingFact[] = [];
  for (const e of importEdges(store)) {
    if (!e.toFile) continue;
    const from = layerOf(e.from);
    const to = layerOf(e.toFile);
    if (from < 0 || to < 0 || from <= to) continue;
    const loc = location(e);
    const fromLayer = patterns[from]!.name;
    const toLayer = patterns[to]!.name;
    out.push({
      id: findingId("layers", loc, [e.edge.fromId, e.edge.toId]),
      ruleId: "layers",
      severity: config.layerSeverity,
      message: `${e.from} (layer ${fromLayer}) imports ${e.toFile} from the higher layer ${toLayer}`,
      location: loc,
      evidence: { fromLayer, toLayer, order: patterns.map((p) => p.name), import: importEvidence(e) },
    });
  }
  return out;
}

export function cycleFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (!config.noCircular) return [];
  const severity = config.noCircular.severity;
  const edges = importEdges(store).filter((e) => e.toFile !== undefined);
  const files = store.listFiles().map((f) => f.path);
  const graph = new Map<string, string[]>(files.map((f) => [f, []]));
  for (const e of edges) if (graph.has(e.toFile!)) graph.get(e.from)!.push(e.toFile!);
  const out: FindingFact[] = [];
  for (const scc of stronglyConnectedComponents(files, graph)) {
    if (scc.length < 2) continue;
    const members = new Set(scc);
    const inner = edges
      .filter((e) => members.has(e.from) && members.has(e.toFile!))
      .map((e) => ({ from: e.from, to: e.toFile!, line: e.edge.provenance.startLine }));
    const first = inner[0]!;
    const loc = { file: first.from, startLine: first.line, endLine: first.line };
    out.push({
      id: findingId("no-circular", loc, scc.map((f) => `${f}#${MODULE_NAME}`)),
      ruleId: "no-circular",
      severity,
      message: `import cycle between ${scc.join(", ")}`,
      location: loc,
      evidence: { members: scc, imports: inner },
    });
  }
  return out;
}
