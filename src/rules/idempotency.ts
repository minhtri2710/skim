import { findingId, type EffectFact, type EntryPointFact, type FindingFact } from "../model.ts";
import type { CallGraph, Reached } from "../slice/graph.ts";
import type { Condition, IntraSlice } from "../slice/intra.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import type { SourceView } from "../slice/source.ts";
import { displayTarget } from "../slice/target.ts";
import type { RulesConfig } from "./config.ts";

const WRITE_KINDS = new Set(["db-write", "queue-publish", "http-out"]);
const IDEMPOTENCY_KEY = /idempotency[-_ ]?key|x-request-id|dedupe?(lication)?[-_ ]?(id|key)/i;

/** A non-idempotent write: a repeat changes state again. */
function isUnsafeWrite(e: EffectFact): boolean {
  return WRITE_KINDS.has(e.kind) && !e.idempotent;
}

interface Hop {
  symbolId: string;
  /** Line in this symbol of the call leading to the next hop, or of the write for the last hop. */
  line: number;
}

interface Guard {
  kind: "upsert-before" | "read-check" | "idempotency-key" | "extra-guard";
  at: string;
  detail: string;
}

interface PathFacts {
  conditions: (Condition & { at: string })[];
  slices: (IntraSlice & { at: string })[];
}

class IdempotencyChecker {
  constructor(
    private readonly graph: CallGraph,
    private readonly source: SourceView,
    private readonly config: RulesConfig["idempotency"],
  ) {}

  private hops(reached: Map<string, Reached>, r: Reached, write: EffectFact): Hop[] {
    return r.path.map((id, i) => {
      const next = r.path[i + 1];
      return { symbolId: id, line: next === undefined ? write.callSite.startLine : reached.get(next)!.via!.edge.provenance.startLine };
    });
  }

  private pathFacts(hops: readonly Hop[]): PathFacts {
    const conditions: PathFacts["conditions"] = [];
    const slices: PathFacts["slices"] = [];
    for (const hop of hops) {
      const symbol = this.graph.symbol(hop.symbolId)!;
      const at = `${symbol.file}:${hop.line}`;
      for (const c of this.source.conditions(symbol, hop.line)) conditions.push({ ...c, at: `${symbol.file}:${c.startLine}` });
      for (const s of this.source.lineSlices(symbol, hop.line)) slices.push({ ...s, at });
    }
    return { conditions, slices };
  }

  /** True when the symbol performs a db read on the line, directly or through a callee. */
  private readsDbAt(symbolId: string, line: number): boolean {
    if (this.graph.effectsOf(symbolId).some((e) => e.kind === "db-read" && e.callSite.startLine <= line && line <= e.callSite.endLine)) return true;
    return this.graph
      .neighbors(symbolId, "callees")
      .filter((n) => n.edge.provenance.startLine === line)
      .some((n) => this.graph.transitiveEffects(n.id, DEFAULT_DEPTH).some((t) => t.effect.kind === "db-read"));
  }

  private guards(hops: readonly Hop[], facts: PathFacts): Guard[] {
    const out: Guard[] = [];
    for (const hop of hops) {
      const symbol = this.graph.symbol(hop.symbolId)!;
      for (const e of this.graph.effectsOf(hop.symbolId)) {
        if (e.kind === "db-write" && e.idempotent && e.callSite.startLine < hop.line) {
          out.push({ kind: "upsert-before", at: `${symbol.file}:${e.callSite.startLine}`, detail: `${e.operation} ${e.target}` });
        }
      }
    }
    for (const c of facts.conditions) {
      const file = c.at.slice(0, c.at.lastIndexOf(":"));
      const hop = hops.find((h) => this.graph.symbol(h.symbolId)!.file === file && c.startLine <= h.line)!;
      const read = c.deps.find((d) => this.readsDbAt(hop.symbolId, d.startLine));
      if (read) out.push({ kind: "read-check", at: c.at, detail: `${c.text} depends on the db read at line ${read.startLine}` });
    }
    const lines = [...facts.slices.flatMap((s) => s.lines.map((l) => ({ at: s.at, text: l.text }))), ...facts.conditions.map((c) => ({ at: c.at, text: c.text }))];
    const key = lines.find((l) => IDEMPOTENCY_KEY.test(l.text));
    if (key) out.push({ kind: "idempotency-key", at: key.at, detail: key.text });
    for (const pattern of this.config.extraGuards) {
      const re = new RegExp(pattern);
      const hit = lines.find((l) => re.test(l.text)) ?? hops.map((h) => ({ at: displayTarget(h.symbolId), text: h.symbolId })).find((h) => re.test(h.text));
      if (hit) out.push({ kind: "extra-guard", at: hit.at, detail: `/${pattern}/ matches ${hit.text}` });
    }
    return out;
  }

  check(entry: EntryPointFact): FindingFact[] {
    const traversal = this.graph.traverse(entry.symbolId, "callees", DEFAULT_DEPTH);
    const reached = new Map(traversal.map((r) => [r.id, r]));
    const out: FindingFact[] = [];
    for (const r of traversal) {
      for (const write of this.graph.effectsOf(r.id).filter(isUnsafeWrite)) {
        const hops = this.hops(reached, r, write);
        const facts = this.pathFacts(hops);
        if (this.guards(hops, facts).length > 0) continue;
        const writer = this.graph.symbol(r.id)!;
        const location = { file: writer.file, startLine: write.callSite.startLine, endLine: write.callSite.endLine };
        const ruleId = "idempotency";
        out.push({
          id: findingId(ruleId, location, [entry.symbolId, ...r.path]),
          ruleId,
          severity: this.config.severity,
          message:
            `retryable ${entry.kind} entry point ${entry.detail} reaches ${write.kind} ${write.operation} ${write.target} ` +
            `without an idempotency guard (no upsert, dedupe read check, or idempotency key on the path)`,
          location,
          evidence: {
            entryPoint: { target: displayTarget(entry.symbolId), kind: entry.kind, detail: entry.detail, retryable: entry.retryable },
            effect: {
              kind: write.kind,
              operation: write.operation,
              target: write.target,
              at: `${writer.file}:${write.callSite.startLine}`,
              provenance: { source: write.provenance.source, confidence: write.provenance.confidence, detail: write.provenance.detail },
            },
            path: hops.map((h) => {
              const s = this.graph.symbol(h.symbolId)!;
              return {
                target: displayTarget(h.symbolId),
                at: `${s.file}:${h.line}`,
                signature: s.signature,
                callLine: this.source.line(s.file, h.line).trim(),
              };
            }),
            conditions: facts.conditions.map((c) => ({ kind: c.kind, at: c.at, text: c.text })),
            slices: facts.slices.map((s) => ({ at: s.at, lines: s.lines, inputs: s.inputs })),
          },
        });
      }
    }
    return out;
  }
}

export function idempotencyFindings(graph: CallGraph, source: SourceView, config: RulesConfig): FindingFact[] {
  if (!config.idempotency.enabled) return [];
  const checker = new IdempotencyChecker(graph, source, config.idempotency);
  const entries = graph.allEntryPoints().filter((e) => e.retryable);
  const byId = new Map<string, FindingFact>();
  for (const entry of entries) for (const f of checker.check(entry)) if (!byId.has(f.id)) byId.set(f.id, f);
  return [...byId.values()];
}
