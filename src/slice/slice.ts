import type { EffectFact, EntryPointFact, ProvenanceSource, Range } from "../model.ts";
import type { CallGraph, Reached } from "./graph.ts";
import type { IntraSlice } from "./intra.ts";
import type { SourceView } from "./source.ts";
import { displayTarget } from "./target.ts";

export const DEFAULT_DEPTH = 12;

interface SliceEffect {
  kind: string;
  operation: string;
  target: string;
  idempotent: boolean;
  /** "<file>:<line>" of the call site. */
  at: string;
  provenance: { source: ProvenanceSource; confidence: number; detail: string };
  /** Statement-level slice of the call site, when requested. */
  intra?: IntraSlice;
}

interface SliceEntry {
  /** User-facing target "<relpath>:<qualifiedName>". */
  target: string;
  file: string;
  range: Range;
  kind: string;
  signature: string;
  depth: number;
  reason: string;
  /** Targets from the slice start to this entry. */
  path: string[];
  /** How this entry was reached: the edge kind and the line it sits on, with provenance. */
  via: { kind: string; line: number; source: ProvenanceSource; confidence: number; dispatch: boolean } | null;
  effects: SliceEffect[];
  entryPoints: { kind: string; detail: string; retryable: boolean }[];
  snippet: string;
}

export interface Slice {
  direction: "forward" | "backward";
  start: string;
  entries: SliceEntry[];
}

function sliceEffect(e: EffectFact): SliceEffect {
  return {
    kind: e.kind,
    operation: e.operation,
    target: e.target,
    idempotent: e.idempotent,
    at: `${e.provenance.file}:${e.callSite.startLine}`,
    provenance: { source: e.provenance.source, confidence: e.provenance.confidence, detail: e.provenance.detail },
  };
}

function entryPoints(eps: readonly EntryPointFact[]) {
  return eps.map((e) => ({ kind: e.kind, detail: e.detail, retryable: e.retryable }));
}

function effectLabel(e: EffectFact): string {
  return `${e.kind} ${e.operation} ${e.target}${e.idempotent ? " (idempotent)" : ""}`;
}

function entry(graph: CallGraph, source: SourceView, r: Reached, reason: string, withIntra: boolean): SliceEntry {
  const s = graph.symbol(r.id)!;
  const effects = graph.effectsOf(r.id).map((e) => {
    const intra = withIntra ? source.effectSlice(s, e) : undefined;
    return intra ? { ...sliceEffect(e), intra } : sliceEffect(e);
  });
  const via = r.via
    ? {
        kind: r.via.edge.kind,
        line: r.via.edge.provenance.startLine,
        source: r.via.edge.provenance.source,
        confidence: r.via.edge.provenance.confidence,
        dispatch: r.via.dispatch,
      }
    : null;
  // Module symbols span the whole file; show only the line they act on.
  const snippet = s.kind === "module"
    ? source.snippet(s.file, via?.line ?? 1, via?.line ?? 1)
    : source.snippet(s.file, s.range.startLine, s.range.endLine);
  return {
    target: displayTarget(r.id),
    file: s.file,
    range: s.range,
    kind: s.kind,
    signature: s.signature,
    depth: r.depth,
    reason,
    path: r.path.map(displayTarget),
    via,
    effects,
    entryPoints: entryPoints(graph.entryPointsOf(r.id)),
    snippet,
  };
}

function order(entries: SliceEntry[]): SliceEntry[] {
  return entries.sort((a, b) => a.depth - b.depth || (a.target < b.target ? -1 : a.target > b.target ? 1 : 0));
}

/**
 * Forward slice: the start and every function on a call path from it to a side effect.
 * Branches that reach no effect are pruned. With intra, each effect carries its statement-level slice.
 */
export function forwardSlice(graph: CallGraph, source: SourceView, start: string, depth: number, intra: boolean): Slice {
  const reached = graph.traverse(start, "callees", depth);
  const keep = new Set<string>([start]);
  for (const r of reached) if (graph.effectsOf(r.id).length > 0) for (const id of r.path) keep.add(id);
  const entries = reached
    .filter((r) => keep.has(r.id))
    .map((r) => {
      const own = graph.effectsOf(r.id);
      const reason = r.id === start
        ? own.length > 0 ? `start; performs ${own.map(effectLabel).join(", ")}` : "start"
        : own.length > 0 ? `performs ${own.map(effectLabel).join(", ")}` : "on a call path to an effect";
      return entry(graph, source, r, reason, intra);
    });
  return { direction: "forward", start: displayTarget(start), entries: order(entries) };
}

/** Backward slice: callers of the start, transitively, stopping at entry points. */
export function backwardSlice(graph: CallGraph, source: SourceView, start: string, depth: number): Slice {
  const isEntry = (id: string) => graph.entryPointsOf(id).length > 0;
  const reached = graph.traverse(start, "callers", depth, isEntry);
  const entries = reached.map((r) => {
    const eps = graph.entryPointsOf(r.id);
    const reason = eps.length > 0
      ? `entry point: ${eps.map((e) => `${e.kind} ${e.detail}${e.retryable ? " (retryable)" : ""}`).join(", ")}`
      : r.id === start ? "start" : `calls ${displayTarget(r.path[r.path.length - 2]!)}`;
    return entry(graph, source, r, reason, false);
  });
  return { direction: "backward", start: displayTarget(start), entries: order(entries) };
}
