import { serviceOf } from "../link/services.ts";
import type { EvidenceSource, Packet, Section } from "../output/packet.ts";
import { neighborhood } from "../slice/query.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import { displayTarget, resolveTarget } from "../slice/target.ts";
import { symbolEvidence, type NavContext } from "./context.ts";
import { effectText } from "./outline.ts";

interface Side {
  target: string;
  kind: string;
  exported: boolean;
  signature: string;
  lines: number;
  callers: string[];
  callees: string[];
  effects: string[];
  entryPoints: string[];
  /** The service the symbol's file belongs to, and its catalog-info.yaml owner ("" when not declared). */
  service: string;
  owner: string;
}

interface CompareData {
  a: Side;
  b: Side;
  sharedCallers: string[];
  sharedCallees: string[];
}

function side(ctx: NavContext, text: string, evidence: EvidenceSource[]): Side {
  const { symbol } = resolveTarget(ctx.store, ctx.workspace, text);
  evidence.push(symbolEvidence(symbol.file));
  const graph = ctx.graph;
  for (const n of [...graph.neighbors(symbol.id, "callers"), ...graph.neighbors(symbol.id, "callees")]) {
    evidence.push({ source: n.edge.provenance.source, confidence: n.edge.provenance.confidence });
  }
  const effects = graph.transitiveEffects(symbol.id, DEFAULT_DEPTH);
  const services = ctx.store.listServices();
  const service = services.length > 0 ? serviceOf(services, symbol.file) : null;
  for (const e of effects) evidence.push({ source: e.effect.provenance.source, confidence: e.effect.provenance.confidence });
  return {
    target: displayTarget(symbol.id),
    kind: symbol.kind,
    exported: symbol.exported,
    signature: symbol.signature,
    lines: symbol.range.endLine - symbol.range.startLine + 1,
    callers: neighborhood(graph, symbol.id, "callers", 1).map((h) => h.target),
    callees: neighborhood(graph, symbol.id, "callees", 1).map((h) => h.target),
    effects: [...new Set(effects.map((e) => effectText(e.effect)))].sort(),
    entryPoints: graph.entryPointsOf(symbol.id).map((e) => `${e.kind} ${e.detail}`),
    service: service?.name ?? "",
    owner: service?.component?.owner ?? "",
  };
}

function rows(label: string, a: readonly string[], b: readonly string[]): string[] {
  const shared = a.filter((x) => b.includes(x));
  return [
    `${label}: ${a.length} vs ${b.length}, ${shared.length} shared`,
    ...shared.map((x) => `  = ${x}`),
    ...a.filter((x) => !shared.includes(x)).map((x) => `  a ${x}`),
    ...b.filter((x) => !shared.includes(x)).map((x) => `  b ${x}`),
  ];
}

/** Two targets side by side: signature, size, direct callers and callees, transitive effects, entry points. */
export function compare(ctx: NavContext, aText: string, bText: string): Packet<CompareData> {
  const evidence: EvidenceSource[] = [];
  const a = side(ctx, aText, evidence);
  const b = side(ctx, bText, evidence);
  const sections: Section[] = [
    {
      title: "Shape",
      priority: 3,
      lines: [
        `a: ${a.target}  [${a.kind}${a.exported ? ", exported" : ""}] ${a.lines} lines`,
        `   ${a.signature || "(no signature)"}`,
        `b: ${b.target}  [${b.kind}${b.exported ? ", exported" : ""}] ${b.lines} lines`,
        `   ${b.signature || "(no signature)"}`,
        ...(a.owner !== "" || b.owner !== "" ? [`services: a ${a.service} (owner ${a.owner || "not declared"}), b ${b.service} (owner ${b.owner || "not declared"})`] : []),
        ...(a.entryPoints.length + b.entryPoints.length > 0 ? [`entry points: a [${a.entryPoints.join("; ")}] b [${b.entryPoints.join("; ")}]`] : []),
      ],
    },
    { title: "Callers", lines: rows("callers", a.callers, b.callers) },
    { title: "Callees", lines: rows("callees", a.callees, b.callees) },
    { title: "Effects (transitive)", priority: 1, lines: rows("effects", a.effects, b.effects) },
  ];
  return {
    title: `compare ${a.target} with ${b.target}`,
    sections,
    evidence,
    caveats: [],
    next: [
      { tool: "context", args: { target: a.target } },
      { tool: "context", args: { target: b.target } },
      { tool: "path", args: { from: a.target, to: b.target } },
    ],
    data: { a, b, sharedCallers: a.callers.filter((x) => b.callers.includes(x)), sharedCallees: a.callees.filter((x) => b.callees.includes(x)) },
  };
}
