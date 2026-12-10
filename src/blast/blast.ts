import { routeKey, type EdgeFact, type EffectFact, type EntryPointFact, type RouteFact, type SymbolFact } from "../model.ts";
import { serviceOf } from "../link/services.ts";
import { CallGraph } from "../slice/graph.ts";
import { displayTarget, lineTarget } from "../slice/target.ts";
import type { Store } from "../store/db.ts";
import type { FileDiff } from "./git.ts";

type Classification = "SAFE" | "WATCH" | "BREAKING";

export const EXIT_CODES: Record<Classification, number> = { SAFE: 0, WATCH: 1, BREAKING: 2 };
const RANK: Record<Classification, number> = { SAFE: 0, WATCH: 1, BREAKING: 2 };
const REACH_DEPTH = 20;

type ChangeKind = "added" | "removed" | "modified" | "moved";

interface EffectSummary {
  kind: string;
  operation: string;
  target: string;
  idempotent: boolean;
}

interface SymbolChange {
  classification: Classification;
  change: ChangeKind;
  target: string;
  kind: string;
  exported: boolean;
  /** Changed lines in head (or base for removed symbols), as a pasteable target. */
  lines: string;
  reasons: string[];
  /** Signature in base and head; null where the symbol does not exist. */
  signature: { before: string | null; after: string | null };
  /** Callers and readers in other files (base graph for removed symbols). */
  externalDependents: string[];
  /** Entry points that reach this symbol, with the path from the entry point. */
  entryPoints: { target: string; detail: string; retryable: boolean; path: string[] }[];
  effects: { added: EffectSummary[]; removed: EffectSummary[]; transitive: EffectSummary[] };
}

interface EntryPointChange {
  classification: Classification;
  change: "added" | "removed";
  kind: string;
  detail: string;
  target: string;
}

/** A contract another service depends on, changed in a way that breaks it. */
interface LinkChange {
  classification: Classification;
  change: "route-removed" | "contract-changed" | "handler-changed" | "topic-unlinked";
  /** "payments POST /payments" or "topic orders.created". */
  subject: string;
  reason: string;
  /** Call or publish sites in other services, as line targets. */
  consumers: { service: string; target: string; at: string }[];
}

export interface BlastReport {
  base: string;
  head: string;
  classification: Classification;
  changedFiles: string[];
  symbols: SymbolChange[];
  entryPoints: EntryPointChange[];
  links: LinkChange[];
}

function max(a: Classification, b: Classification): Classification {
  return RANK[a] >= RANK[b] ? a : b;
}

function summary(e: EffectFact): EffectSummary {
  return { kind: e.kind, operation: e.operation, target: e.target, idempotent: e.idempotent };
}

function effectKey(e: EffectSummary): string {
  return `${e.kind}|${e.operation}|${e.target}|${e.idempotent}`;
}

function uniqueEffects(list: readonly EffectSummary[]): EffectSummary[] {
  const byKey = new Map(list.map((e) => [effectKey(e), e]));
  return [...byKey.keys()].sort().map((k) => byKey.get(k)!);
}

function overlaps(s: SymbolFact, ranges: readonly { start: number; end: number }[]): { start: number; end: number } | null {
  let lo = Infinity;
  let hi = -Infinity;
  for (const r of ranges) {
    if (r.end < s.range.startLine || r.start > s.range.endLine) continue;
    lo = Math.min(lo, Math.max(r.start, s.range.startLine));
    hi = Math.max(hi, Math.min(r.end, s.range.endLine));
  }
  return lo === Infinity ? null : { start: lo, end: hi };
}

function entryKey(e: EntryPointFact): string {
  return `${e.kind}|${e.detail}`;
}

interface Side {
  store: Store;
  graph: CallGraph;
  symbols: Map<string, SymbolFact>;
}

function side(store: Store): Side {
  return { store, graph: new CallGraph(store), symbols: new Map(store.listSymbols().map((s) => [s.id, s])) };
}

class BlastAnalyzer {
  private readonly base: Side;
  private readonly head: Side;

  constructor(baseStore: Store, headStore: Store) {
    this.base = side(baseStore);
    this.head = side(headStore);
  }

  /** Symbols in other files that call, read, name as a type or import or re-export the symbol. */
  private externalDependents(s: Side, sym: SymbolFact): string[] {
    const ids = new Set(s.graph.neighbors(sym.id, "dependents").map((n) => n.id));
    for (const r of s.store.refsTo(sym.id)) ids.add(r.fromId);
    const users = [...ids].map((id) => s.graph.symbol(id)).filter((d): d is SymbolFact => d !== undefined && d.file !== sym.file);
    // an import or re-export stands for its file only when nothing else in that file uses the symbol
    const files = new Set(users.filter((d) => d.kind !== "module").map((d) => d.file));
    return users
      .filter((d) => d.kind !== "module" || !files.has(d.file))
      .map((d) => displayTarget(d.id))
      .sort();
  }

  private reachingEntryPoints(s: Side, id: string): SymbolChange["entryPoints"] {
    const isEntry = (x: string) => s.graph.entryPointsOf(x).length > 0;
    return s.graph
      .traverse(id, "dependents", REACH_DEPTH, isEntry)
      .flatMap((r) =>
        s.graph.entryPointsOf(r.id).map((e) => ({
          target: displayTarget(r.id),
          detail: `${e.kind} ${e.detail}`,
          retryable: e.retryable,
          path: [...r.path].reverse().map(displayTarget),
        })),
      );
  }

  private transitive(s: Side, id: string): EffectSummary[] {
    return uniqueEffects(s.graph.transitiveEffects(id, REACH_DEPTH).map((t) => summary(t.effect)));
  }

  private symbolChange(change: ChangeKind, before: SymbolFact | undefined, after: SymbolFact | undefined, lines: string): SymbolChange {
    const sym = (after ?? before)!;
    const s = after ? this.head : this.base;
    const reasons: string[] = [];
    let classification: Classification = "SAFE";
    const own = (x: Side, f: SymbolFact | undefined) => uniqueEffects(f ? x.graph.effectsOf(f.id).map(summary) : []);
    const beforeFx = own(this.base, before);
    const afterFx = own(this.head, after);
    const beforeKeys = new Set(beforeFx.map(effectKey));
    const afterKeys = new Set(afterFx.map(effectKey));
    const added = afterFx.filter((e) => !beforeKeys.has(effectKey(e)));
    const removed = beforeFx.filter((e) => !afterKeys.has(effectKey(e)));
    const external = before ? this.externalDependents(this.base, before) : [];
    const signatureChanged = before !== undefined && after !== undefined && before.signature !== after.signature;
    const wasExported = before?.exported === true;

    if (wasExported && change === "removed" && external.length > 0) {
      classification = "BREAKING";
      reasons.push(`exported symbol removed while ${external.length} symbol(s) in other files use it`);
    }
    if (wasExported && signatureChanged && external.length > 0) {
      classification = "BREAKING";
      reasons.push(`exported signature changed while ${external.length} symbol(s) in other files use it`);
    }
    if (wasExported && after !== undefined && !after.exported && external.length > 0) {
      classification = "BREAKING";
      reasons.push("symbol is no longer exported while other files use it");
    }
    const entryPoints = this.reachingEntryPoints(s, sym.id);
    const transitive = this.transitive(s, sym.id);
    if (entryPoints.length > 0) {
      classification = max(classification, "WATCH");
      reasons.push(`reachable from ${entryPoints.length} entry point(s)`);
    }
    if (transitive.length > 0) {
      classification = max(classification, "WATCH");
      reasons.push(`performs ${transitive.length} side effect(s) directly or through callees`);
    }
    if (added.length > 0 || removed.length > 0) {
      classification = max(classification, "WATCH");
      reasons.push(`own effects changed (+${added.length} -${removed.length})`);
    }
    if (reasons.length === 0) reasons.push("no exported contract, entry point or side effect involved");
    return {
      classification,
      change,
      target: displayTarget(sym.id),
      kind: sym.kind,
      exported: sym.exported,
      lines,
      reasons,
      signature: { before: before?.signature ?? null, after: after?.signature ?? null },
      externalDependents: external,
      entryPoints,
      effects: { added, removed, transitive },
    };
  }

  /** Innermost symbols of a file overlapping changed lines; a parent is kept only for lines its children do not cover. */
  private touched(symbols: readonly SymbolFact[], ranges: FileDiff["newRanges"]): Map<string, string> {
    const out = new Map<string, string>();
    for (const r of ranges) {
      for (let line = r.start; line <= Math.min(r.end, 1_000_000); line++) {
        let best: SymbolFact | undefined;
        for (const s of symbols) {
          if (s.range.startLine > line || s.range.endLine < line) continue;
          if (!best || s.range.endLine - s.range.startLine <= best.range.endLine - best.range.startLine) best = s;
        }
        if (!best) break;
        const hit = overlaps(best, [r])!;
        if (!out.has(best.id)) out.set(best.id, lineTarget(best.file, hit.start, hit.end));
      }
    }
    return out;
  }

  /**
   * Cross-service contracts: a route other services call that is gone, whose declared contract or handler
   * signature changed, and topic links from a publisher to a consumer in another service that no longer hold.
   */
  private linkChanges(): LinkChange[] {
    const services = this.base.store.listServices();
    if (services.length < 2) return [];
    const svc = (symbolId: string) => serviceOf(services, symbolId.slice(0, symbolId.indexOf("#"))).name;
    const consumer = (e: EdgeFact) => ({ service: svc(e.fromId), target: displayTarget(e.fromId), at: lineTarget(e.provenance.file, e.provenance.startLine) });
    const group = (routes: readonly RouteFact[]) => {
      const out = new Map<string, RouteFact[]>();
      for (const r of routes) out.set(routeKey(r), [...(out.get(routeKey(r)) ?? []), r]);
      return out;
    };
    const baseRoutes = group(this.base.store.listRoutes());
    const headRoutes = group(this.head.store.listRoutes());
    const callers = new Map<string, EdgeFact[]>();
    for (const e of this.base.store.listEdges("calls-route")) callers.set(e.toId, [...(callers.get(e.toId) ?? []), e]);
    const out: LinkChange[] = [];
    for (const [key, edges] of callers) {
      const before = baseRoutes.get(key) ?? [];
      const service = before[0]?.service;
      const external = edges.filter((e) => svc(e.fromId) !== service).map(consumer);
      if (external.length === 0 || service === undefined) continue;
      const subject = key.slice("route:".length);
      const after = headRoutes.get(key) ?? [];
      const push = (change: LinkChange["change"], reason: string) => out.push({ classification: "BREAKING", change, subject, reason, consumers: external });
      if (after.length === 0) {
        push("route-removed", `route no longer served or declared by ${service} while ${external.length} call site(s) in other services use it`);
        continue;
      }
      if (before.some((r) => r.handlerId !== "") && after.every((r) => r.handlerId === "")) {
        push("route-removed", `no handler serves the route any more (${after.map((r) => `declared in ${r.provenance.file}:${r.provenance.startLine}`).join(", ")}) while ${external.length} call site(s) in other services use it`);
        continue;
      }
      const hashes = (rs: readonly RouteFact[]) => rs.filter((r) => r.schemaHash !== "").map((r) => `${r.provenance.file}|${r.schemaHash}`).sort().join(",");
      if (hashes(before) !== hashes(after)) push("contract-changed", "declared request or response contract changed (OpenAPI parameters, request body or responses)");
      for (const r of before) {
        if (r.handlerId === "") continue;
        const a = this.base.symbols.get(r.handlerId);
        const b = this.head.symbols.get(r.handlerId);
        if (a && b && a.signature !== b.signature) push("handler-changed", `handler ${displayTarget(r.handlerId)} signature changed: ${a.signature} -> ${b.signature}`);
      }
    }
    const headLinks = new Set(this.head.store.listEdges("publishes-to").map((e) => `${e.fromId}|${e.toId}|${e.provenance.detail}`));
    const byTopic = new Map<string, EdgeFact[]>();
    for (const e of this.base.store.listEdges("publishes-to")) {
      if (svc(e.fromId) === svc(e.toId) || headLinks.has(`${e.fromId}|${e.toId}|${e.provenance.detail}`)) continue;
      byTopic.set(e.provenance.detail, [...(byTopic.get(e.provenance.detail) ?? []), e]);
    }
    for (const [topic, edges] of byTopic) {
      const consumers = [...new Map(edges.map((e) => [e.fromId, consumer(e)])).values()];
      const lost = [...new Set(edges.map((e) => displayTarget(e.toId)))].join(", ");
      out.push({ classification: "BREAKING", change: "topic-unlinked", subject: `topic ${topic}`, reason: `publisher and consumer no longer meet on ${topic} (consumer ${lost})`, consumers });
    }
    return out.sort((a, b) => (a.subject < b.subject ? -1 : a.subject > b.subject ? 1 : a.change < b.change ? -1 : a.change > b.change ? 1 : 0));
  }

  analyze(diffs: readonly FileDiff[], baseLabel: string, headLabel: string): BlastReport {
    const changes: SymbolChange[] = [];
    const changedFiles = new Set<string>();
    for (const d of diffs) {
      const beforeSyms = d.oldPath ? this.base.store.listSymbols(d.oldPath) : [];
      const afterSyms = d.newPath ? this.head.store.listSymbols(d.newPath) : [];
      if (beforeSyms.length === 0 && afterSyms.length === 0) continue;
      changedFiles.add((d.newPath ?? d.oldPath)!);
      const beforeById = new Map(beforeSyms.map((s) => [s.id, s]));
      const afterById = new Map(afterSyms.map((s) => [s.id, s]));
      const touchedAfter = this.touched(afterSyms, d.newRanges);
      const touchedBefore = this.touched(beforeSyms, d.oldRanges);
      const removed = beforeSyms.filter((s) => !afterById.has(s.id));
      const added = afterSyms.filter((s) => !beforeById.has(s.id));
      // an unchanged body under a new id (e.g. an anonymous callback that moved lines) is a move, not a change
      const sameBody = (a: SymbolFact, b: SymbolFact) => a.kind === b.kind && a.bodyHash === b.bodyHash && a.signature === b.signature;
      const movedFrom = new Map<string, SymbolFact>();
      for (const a of added) {
        const match = removed.find((r) => sameBody(r, a) && ![...movedFrom.values()].includes(r));
        if (match) movedFrom.set(a.id, match);
      }
      const movedOld = new Set([...movedFrom.values()].map((s) => s.id));
      for (const r of removed) {
        if (movedOld.has(r.id)) continue;
        changes.push(this.symbolChange("removed", r, undefined, touchedBefore.get(r.id) ?? lineTarget(r.file, r.range.startLine, r.range.endLine)));
      }
      for (const a of afterSyms) {
        const lines = touchedAfter.get(a.id) ?? lineTarget(a.file, a.range.startLine, a.range.endLine);
        const before = beforeById.get(a.id);
        if (!before) {
          if (!movedFrom.has(a.id)) changes.push(this.symbolChange("added", undefined, a, lines));
          continue;
        }
        if (before.bodyHash !== a.bodyHash || before.signature !== a.signature || before.exported !== a.exported) {
          changes.push(this.symbolChange("modified", before, a, lines));
        }
      }
    }

    const entryChanges: EntryPointChange[] = [];
    const baseEntries = new Map(this.base.store.listEntryPoints().map((e) => [entryKey(e), e]));
    const headEntries = new Map(this.head.store.listEntryPoints().map((e) => [entryKey(e), e]));
    for (const [key, e] of baseEntries) {
      if (headEntries.has(key)) continue;
      entryChanges.push({ classification: "BREAKING", change: "removed", kind: e.kind, detail: e.detail, target: displayTarget(e.symbolId) });
    }
    for (const [key, e] of headEntries) {
      if (baseEntries.has(key)) continue;
      entryChanges.push({ classification: "WATCH", change: "added", kind: e.kind, detail: e.detail, target: displayTarget(e.symbolId) });
    }

    const order = (a: { classification: Classification; target: string }, b: { classification: Classification; target: string }) =>
      RANK[b.classification] - RANK[a.classification] || (a.target < b.target ? -1 : a.target > b.target ? 1 : 0);
    changes.sort(order);
    entryChanges.sort((a, b) => order(a, b) || (a.detail < b.detail ? -1 : a.detail > b.detail ? 1 : 0));
    const links = this.linkChanges();
    const classification = [...changes, ...entryChanges, ...links].reduce<Classification>((acc, c) => max(acc, c.classification), "SAFE");
    return { base: baseLabel, head: headLabel, classification, changedFiles: [...changedFiles].sort(), symbols: changes, entryPoints: entryChanges, links };
  }
}

export function blastRadius(baseStore: Store, headStore: Store, diffs: readonly FileDiff[], baseLabel: string, headLabel: string): BlastReport {
  return new BlastAnalyzer(baseStore, headStore).analyze(diffs, baseLabel, headLabel);
}
