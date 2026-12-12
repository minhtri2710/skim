import { isTypeScriptFamily } from "../lang/registry.ts";
import { findingId, MODULE_NAME, type DependencyType, type FindingFact } from "../model.ts";
import { stronglyConnectedComponents } from "../index/merkle.ts";
import type { Store } from "../store/db.ts";
import type { RulesConfig } from "./config.ts";
import { dependencyTypesOf, importEdges, importEvidence, location, targetOf, type ImportEdge } from "./imports.ts";

interface FromCondition {
  path?: string | undefined;
  pathNot?: string | undefined;
}

interface TargetCondition {
  path?: string | undefined;
  pathNot?: string | undefined;
  package?: string | undefined;
  dependencyTypes?: readonly DependencyType[] | undefined;
  dependencyTypesNot?: readonly DependencyType[] | undefined;
  couldNotResolve?: boolean | undefined;
  moreThanOneDependencyType?: boolean | undefined;
}

/** The package.json dependency fields, for moreThanOneDependencyType (npm-bundled always comes with npm). */
const DECLARING: readonly DependencyType[] = ["npm", "npm-dev", "npm-optional", "npm-peer"];

/** Groups of from.path's match ([whole, $1, $2, ...]); null when the file does not satisfy the from condition. */
function fromMatcher(c: FromCondition): (file: string) => readonly string[] | null {
  const path = c.path === undefined ? undefined : new RegExp(c.path);
  const pathNot = c.pathNot === undefined ? undefined : new RegExp(c.pathNot);
  return (file) => {
    if (pathNot?.test(file)) return null;
    if (!path) return [file];
    const m = path.exec(file);
    return m ? m.map((g) => g ?? "") : null;
  };
}

const escapeRegex = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** A to.path or to.pathNot regex with $1..$9 replaced by from.path's groups, as literal text (dependency-cruiser's back-references). */
function backReferenced(source: string): (groups: readonly string[]) => RegExp {
  if (!/\$[1-9]/.test(source)) {
    const re = new RegExp(source);
    return () => re;
  }
  const cache = new Map<string, RegExp>();
  return (groups) => {
    const key = groups.join("\0");
    let re = cache.get(key);
    if (!re) {
      re = new RegExp(source.replace(/\$([1-9])/g, (_, n: string) => escapeRegex(groups[Number(n)] ?? "")));
      cache.set(key, re);
    }
    return re;
  };
}

/** A file condition (path must match, pathNot must not), with back-references; an external target passes pathNot and fails path. */
function pathMatcher(c: { path?: string | undefined; pathNot?: string | undefined }): (file: string | undefined, groups: readonly string[]) => boolean {
  const path = c.path === undefined ? undefined : backReferenced(c.path);
  const pathNot = c.pathNot === undefined ? undefined : backReferenced(c.pathNot);
  return (file, groups) => {
    if (path && (file === undefined || !path(groups).test(file))) return false;
    return !(pathNot && file !== undefined && pathNot(groups).test(file));
  };
}

/** Matcher of an import target: every condition set must hold. */
function targetMatcher(c: TargetCondition): (e: ImportEdge, groups: readonly string[]) => boolean {
  const path = pathMatcher(c);
  const pkg = c.package === undefined ? undefined : new RegExp(`^(?:${c.package})$`);
  return (e, groups) => {
    if (!path(e.toFile, groups)) return false;
    if (pkg && (e.toPackage === undefined || !pkg.test(e.toPackage))) return false;
    const types = dependencyTypesOf(e);
    if (c.dependencyTypes && !c.dependencyTypes.some((t) => types.includes(t))) return false;
    if (c.dependencyTypesNot?.some((t) => types.includes(t))) return false;
    if (c.couldNotResolve !== undefined && c.couldNotResolve !== (e.toUnresolved !== undefined)) return false;
    return c.moreThanOneDependencyType === undefined || c.moreThanOneDependencyType === types.filter((t) => DECLARING.includes(t)).length > 1;
  };
}

function typesNote(e: ImportEdge): string {
  const types = dependencyTypesOf(e);
  return types.length > 0 ? ` (${types.join(", ")})` : "";
}

/** Project import graph: outgoing edges per file, sorted by target then line. */
function fileGraph(edges: readonly ImportEdge[]): Map<string, ImportEdge[]> {
  const next = new Map<string, ImportEdge[]>();
  for (const e of edges) {
    if (e.toFile === undefined || e.toFile === e.from) continue;
    const list = next.get(e.from);
    if (list) list.push(e);
    else next.set(e.from, [e]);
  }
  for (const list of next.values()) list.sort((a, b) => (a.toFile! < b.toFile! ? -1 : a.toFile! > b.toFile! ? 1 : a.edge.provenance.startLine - b.edge.provenance.startLine));
  return next;
}

interface ViaCondition {
  via?: RegExp | undefined;
  viaNot?: RegExp | undefined;
}

const regexOf = (s: string | undefined) => (s === undefined ? undefined : new RegExp(s));

/**
 * Shortest import chain (breadth-first over sorted neighbors) from start to each file isTarget accepts. Modules strictly
 * between start and the target count for via and viaNot: with via the chain must pass through a matching module,
 * with viaNot none may lie on it.
 */
function chains(next: ReadonlyMap<string, readonly ImportEdge[]>, start: string, isTarget: (file: string) => boolean, cond: ViaCondition): Map<string, ImportEdge[]> {
  const out = new Map<string, ImportEdge[]>();
  // a state is a file plus whether the chain to it passed a via module (always true without via)
  const key = (file: string, passed: boolean) => `${passed ? 1 : 0}${file}`;
  const startPassed = cond.via === undefined;
  const back = new Map<string, { edge: ImportEdge; prev: string } | null>([[key(start, startPassed), null]]);
  const queue: [string, boolean][] = [[start, startPassed]];
  while (queue.length > 0) {
    const [cur, passed] = queue.shift()!;
    for (const e of next.get(cur) ?? []) {
      const to = e.toFile!;
      if (passed && to !== start && isTarget(to) && !out.has(to)) {
        const chain = [e];
        for (let k = key(cur, passed); back.get(k); k = back.get(k)!.prev) chain.unshift(back.get(k)!.edge);
        out.set(to, chain);
      }
      if (to === start || cond.viaNot?.test(to)) continue;
      const nextPassed = passed || (cond.via?.test(to) ?? false);
      const k = key(to, nextPassed);
      if (back.has(k)) continue;
      back.set(k, { edge: e, prev: key(cur, passed) });
      queue.push([to, nextPassed]);
    }
  }
  return out;
}

/** The modules of a chain in order, from its first importer to its last target. */
function pathOf(chain: readonly ImportEdge[]): string[] {
  return [chain[0]!.from, ...chain.map((e) => e.toFile!)];
}

const commentOf = (comment: string | undefined) => (comment ? `: ${comment}` : "");

export function allowedFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (config.allowed.length === 0) return [];
  const rules = config.allowed.map((r) => ({ from: fromMatcher(r.from), to: targetMatcher(r.to) }));
  const permitted = (e: ImportEdge) =>
    rules.some((r) => {
      const groups = r.from(e.from);
      return groups !== null && r.to(e, groups);
    });
  return importEdges(store.listEdges("imports"))
    .filter((e) => !permitted(e))
    .map((e) => {
      const loc = location(e);
      return {
        id: findingId("allowed", loc, [e.edge.fromId, e.edge.toId]),
        ruleId: "allowed",
        severity: config.allowedSeverity,
        message: `${e.from} imports ${targetOf(e)}${typesNote(e)}, which no allowed rule permits`,
        location: loc,
        evidence: { import: importEvidence(e) },
      };
    });
}

/** Shortest import chain from each source to each target a reachable rule forbids (a direct import counts). */
export function reachableFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (config.reachable.length === 0) return [];
  const next = fileGraph(importEdges(store.listEdges("imports")));
  const files = store.listFiles().map((f) => f.path);
  const out: FindingFact[] = [];
  for (const rule of config.reachable) {
    const from = fromMatcher(rule.from);
    const to = pathMatcher(rule.to);
    const cond = { via: regexOf(rule.to.via), viaNot: regexOf(rule.to.viaNot) };
    for (const start of files) {
      const groups = from(start);
      if (groups === null) continue;
      const found = chains(next, start, (f) => to(f, groups) && from(f) === null, cond);
      for (const target of [...found.keys()].sort()) {
        const chain = found.get(target)!;
        const loc = location(chain[0]!);
        const ruleId = `reachable:${rule.name}`;
        const path = pathOf(chain);
        out.push({
          id: findingId(ruleId, loc, [`${start}#${MODULE_NAME}`, `${target}#${MODULE_NAME}`]),
          ruleId,
          severity: rule.severity,
          message: `${start} reaches ${target} through ${chain.length} imports (${path.join(" -> ")}), which rule "${rule.name}" forbids${commentOf(rule.comment)}`,
          location: loc,
          evidence: { rule: rule.name, path, chain: chain.map((e) => ({ from: e.from, to: e.toFile, line: e.edge.provenance.startLine, dependencyTypes: dependencyTypesOf(e) })) },
        });
      }
    }
  }
  return out;
}

/** TS/JS and Python files (the languages whose files form an import graph) that import nothing and nothing imports. */
function orphans(store: Store, edges: readonly ImportEdge[]): string[] {
  const linked = new Set<string>();
  for (const e of edges) {
    linked.add(e.from);
    if (e.toFile !== undefined) linked.add(e.toFile);
  }
  return store
    .listFiles()
    .filter((f) => (isTypeScriptFamily(f.language) || f.language === "python") && !linked.has(f.path))
    .map((f) => f.path)
    .sort();
}

/**
 * Imports a forbidden rule matches; with to.circular only those that close an import cycle (honoring via and viaNot).
 * A rule with from.orphan matches files instead: orphans satisfying from.path and from.pathNot.
 */
export function forbiddenFindings(store: Store, config: RulesConfig): FindingFact[] {
  if (config.forbidden.length === 0) return [];
  const edges = importEdges(store.listEdges("imports"));
  const next = fileGraph(edges);
  const out: FindingFact[] = [];
  let orphanFiles: string[] | undefined;
  for (const rule of config.forbidden) {
    const from = fromMatcher(rule.from);
    const ruleId = `forbidden:${rule.name}`;
    if (rule.to === undefined) {
      orphanFiles ??= orphans(store, edges);
      for (const file of orphanFiles.filter((f) => from(f) !== null)) {
        const loc = { file, startLine: 1, endLine: 1 };
        out.push({
          id: findingId(ruleId, loc, [`${file}#${MODULE_NAME}`]),
          ruleId,
          severity: rule.severity,
          message: `${file} is an orphan (no imports and no importers), which rule "${rule.name}" forbids${commentOf(rule.comment)}`,
          location: loc,
          evidence: { rule: rule.name, orphan: file },
        });
      }
      continue;
    }
    const to = targetMatcher(rule.to);
    const cond = { via: regexOf(rule.to.via), viaNot: regexOf(rule.to.viaNot) };
    const why = `rule "${rule.name}" forbids${commentOf(rule.comment)}`;
    for (const e of edges) {
      const groups = from(e.from);
      if (groups === null || !to(e, groups)) continue;
      const loc = location(e);
      const id = findingId(ruleId, loc, [e.edge.fromId, e.edge.toId]);
      if (!rule.to.circular) {
        out.push({ id, ruleId, severity: rule.severity, message: `${e.from} imports ${targetOf(e)}${typesNote(e)}, which ${why}`, location: loc, evidence: { rule: rule.name, import: importEvidence(e) } });
        continue;
      }
      if (e.toFile === undefined || e.toFile === e.from) continue;
      // the cycle: this import, then the shortest chain from its target back to the importer; the target counts for via
      const onCycle = (f: string) => f === e.from;
      const startBlocked = cond.viaNot?.test(e.toFile) ?? false;
      const startVia = cond.via?.test(e.toFile) ?? false;
      const rest = startBlocked ? undefined : chains(next, e.toFile, onCycle, { via: startVia ? undefined : cond.via, viaNot: cond.viaNot }).get(e.from);
      if (!rest) continue;
      const cycle = [e.from, ...pathOf(rest)];
      out.push({
        id,
        ruleId,
        severity: rule.severity,
        message: `${e.from} imports ${e.toFile}${typesNote(e)} in the cycle ${cycle.join(" -> ")}, which ${why}`,
        location: loc,
        evidence: { rule: rule.name, import: importEvidence(e), cycle },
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
  for (const e of importEdges(store.listEdges("imports"))) {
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
  const edges = importEdges(store.listEdges("imports")).filter((e) => e.toFile !== undefined);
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
