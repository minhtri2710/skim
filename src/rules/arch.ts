import { findingId, MODULE_NAME, type EdgeFact, type FindingFact } from "../model.ts";
import { stronglyConnectedComponents } from "../index/merkle.ts";
import type { Store } from "../store/db.ts";
import type { RulesConfig } from "./config.ts";

interface ImportEdge {
  from: string;
  /** Project file, when the import targets one. */
  toFile?: string;
  /** External package, when the import targets one. */
  toPackage?: string;
  edge: EdgeFact;
}

const EXT_MODULE = /^ext:(.+)#<module>$/;

function fileOf(moduleId: string): string | undefined {
  const suffix = `#${MODULE_NAME}`;
  return moduleId.endsWith(suffix) && !moduleId.startsWith("ext:") ? moduleId.slice(0, -suffix.length) : undefined;
}

function importEdges(store: Store): ImportEdge[] {
  return store.listEdges("imports").flatMap((edge): ImportEdge[] => {
    const from = fileOf(edge.fromId);
    if (!from) return [];
    const toFile = fileOf(edge.toId);
    if (toFile) return [{ from, toFile, edge }];
    const pkg = EXT_MODULE.exec(edge.toId)?.[1];
    return pkg ? [{ from, toPackage: pkg, edge }] : [];
  });
}

function location(e: ImportEdge) {
  return { file: e.from, startLine: e.edge.provenance.startLine, endLine: e.edge.provenance.endLine };
}

function importEvidence(e: ImportEdge) {
  return {
    from: e.from,
    to: e.toFile ?? e.toPackage,
    line: e.edge.provenance.startLine,
    specifier: e.edge.provenance.detail,
    provenance: { source: e.edge.provenance.source, confidence: e.edge.provenance.confidence },
  };
}

export function forbiddenFindings(store: Store, config: RulesConfig): FindingFact[] {
  const edges = importEdges(store);
  const out: FindingFact[] = [];
  for (const rule of config.forbidden) {
    const from = new RegExp(rule.from.path);
    const to = rule.to.path !== undefined ? new RegExp(rule.to.path) : undefined;
    for (const e of edges) {
      if (!from.test(e.from)) continue;
      const hit = to ? e.toFile !== undefined && to.test(e.toFile) : e.toPackage === rule.to.package;
      if (!hit) continue;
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
