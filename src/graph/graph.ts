import type { EdgeKind } from "../model.ts";
import type { NavContext } from "../nav/context.ts";
import { STATIC_CAVEAT, type EvidenceSource, type NextStep, type Packet } from "../output/packet.ts";
import { importEdges } from "../rules/imports.ts";
import { displayTarget, normalizeFile, resolveTarget, TargetError } from "../slice/target.ts";

export const GRAPH_LEVELS = ["symbol", "module", "project"] as const;
export type GraphLevel = (typeof GRAPH_LEVELS)[number];
const GRAPH_FORMATS = ["dot", "mermaid", "json"] as const;
type GraphFormat = (typeof GRAPH_FORMATS)[number];

interface GraphNode {
  id: string;
  label: string;
  /** The project (module and symbol level) or "" for the implicit project. */
  group: string;
}

interface GraphEdge {
  from: string;
  to: string;
  /** Number of import or call sites the edge stands for. */
  weight: number;
}

interface GraphData {
  level: GraphLevel;
  focus: string | null;
  depth: number | null;
  nodes: GraphNode[];
  edges: GraphEdge[];
}

const SYMBOL_EDGES: ReadonlySet<EdgeKind> = new Set(["calls", "instantiates", "references"]);

const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

function addEdge(map: Map<string, GraphEdge>, from: string, to: string): void {
  if (from === to) return;
  const key = `${from}\0${to}`;
  const e = map.get(key);
  if (e) e.weight++;
  else map.set(key, { from, to, weight: 1 });
}

function fullGraph(ctx: NavContext, level: GraphLevel): { nodes: Map<string, GraphNode>; edges: Map<string, GraphEdge> } {
  const projectOf = (file: string) => ctx.workspace.projectOf(file)?.name ?? "";
  const nodes = new Map<string, GraphNode>();
  const edges = new Map<string, GraphEdge>();
  if (level === "symbol") {
    for (const s of ctx.store.listSymbols()) if (s.kind !== "module") nodes.set(s.id, { id: s.id, label: displayTarget(s.id), group: projectOf(s.file) });
    for (const e of ctx.store.listEdges()) if (SYMBOL_EDGES.has(e.kind) && nodes.has(e.fromId) && nodes.has(e.toId)) addEdge(edges, e.fromId, e.toId);
    return { nodes, edges };
  }
  const modules = ctx.store.listSymbols().filter((s) => s.kind === "module").map((s) => s.file);
  if (level === "module") {
    for (const f of modules) nodes.set(f, { id: f, label: f, group: projectOf(f) });
    for (const e of importEdges(ctx.store.listEdges("imports"))) if (e.toFile !== undefined && nodes.has(e.toFile)) addEdge(edges, e.from, e.toFile);
    return { nodes, edges };
  }
  for (const p of ctx.workspace.projects) nodes.set(p.name, { id: p.name, label: p.name === "" ? "(root)" : p.name, group: p.name });
  for (const e of importEdges(ctx.store.listEdges("imports"))) if (e.toFile !== undefined) addEdge(edges, projectOf(e.from), projectOf(e.toFile));
  return { nodes, edges };
}

/** Node id of the focus target at a level: a symbol target, a file (or the file of a target), or a project name. */
function focusId(ctx: NavContext, level: GraphLevel, focus: string, nodes: ReadonlyMap<string, GraphNode>): string {
  if (level === "symbol") {
    const { symbol } = resolveTarget(ctx.store, ctx.workspace, focus);
    if (symbol.kind === "module") throw new TargetError(`focus "${focus}" names a module; use --level module or a symbol target`);
    return symbol.id;
  }
  if (level === "module") {
    // a file, or a target inside it ("src/db.ts:saveOrder" focuses src/db.ts)
    const candidates = [normalizeFile(focus, ctx.workspace), normalizeFile(focus.replace(/:[^:/]+$/, ""), ctx.workspace)];
    const file = candidates.find((c) => nodes.has(c));
    if (file === undefined) throw new TargetError(`"${candidates[1]}" is not an analyzed module`);
    return file;
  }
  if (!nodes.has(focus)) throw new TargetError(`no workspace project "${focus}"; projects: ${[...nodes.values()].map((n) => n.label).join(", ")}`);
  return focus;
}

/** Nodes within depth hops of the focus, following edges in both directions. */
function neighborhood(start: string, depth: number, edges: readonly GraphEdge[]): Set<string> {
  const adj = new Map<string, string[]>();
  for (const e of edges) {
    adj.set(e.from, [...(adj.get(e.from) ?? []), e.to]);
    adj.set(e.to, [...(adj.get(e.to) ?? []), e.from]);
  }
  const seen = new Set([start]);
  let frontier = [start];
  for (let d = 0; d < depth && frontier.length > 0; d++) {
    const next: string[] = [];
    for (const n of frontier) for (const m of adj.get(n) ?? []) if (!seen.has(m)) (seen.add(m), next.push(m));
    frontier = next;
  }
  return seen;
}

/** Dependency graph at one level, whole or around a focus, with nodes and edges in sorted order. */
export function buildGraph(ctx: NavContext, level: GraphLevel, focus: string | undefined, depth: number): GraphData {
  const full = fullGraph(ctx, level);
  let nodes = [...full.nodes.values()];
  let edges = [...full.edges.values()];
  let focusNode: string | null = null;
  if (focus !== undefined) {
    focusNode = focusId(ctx, level, focus, full.nodes);
    const keep = neighborhood(focusNode, depth, edges);
    nodes = nodes.filter((n) => keep.has(n.id));
    edges = edges.filter((e) => keep.has(e.from) && keep.has(e.to));
  }
  return {
    level,
    focus: focusNode,
    depth: focus === undefined ? null : depth,
    nodes: nodes.sort((a, b) => cmp(a.id, b.id)),
    edges: edges.sort((a, b) => cmp(a.from, b.from) || cmp(a.to, b.to)),
  };
}

const dotString = (s: string) => `"${s.replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\n/g, "\\n")}"`;

export function toDot(g: GraphData): string {
  const lines = ["digraph skim {", "  rankdir=LR;", "  node [shape=box];"];
  for (const n of g.nodes) lines.push(`  ${dotString(n.id)} [label=${dotString(n.label)}${n.id === g.focus ? ", style=bold" : ""}];`);
  for (const e of g.edges) lines.push(`  ${dotString(e.from)} -> ${dotString(e.to)}${e.weight > 1 ? ` [label="${e.weight}"]` : ""};`);
  lines.push("}");
  return lines.join("\n");
}

/** Mermaid flowchart; node ids are positional (n0, n1, ...) because Mermaid ids cannot hold paths. */
export function toMermaid(g: GraphData): string {
  const ids = new Map(g.nodes.map((n, i) => [n.id, `n${i}`]));
  const label = (s: string) => `"${s.replace(/"/g, "#quot;")}"`;
  const lines = ["graph LR"];
  for (const n of g.nodes) lines.push(`  ${ids.get(n.id)}[${label(n.label)}]`);
  for (const e of g.edges) lines.push(`  ${ids.get(e.from)} -->${e.weight > 1 ? `|${e.weight}|` : ""} ${ids.get(e.to)}`);
  if (g.focus !== null) lines.push(`  style ${ids.get(g.focus)} stroke-width:3px`);
  return lines.join("\n");
}

export function renderGraph(g: GraphData, format: GraphFormat): string {
  return format === "dot" ? toDot(g) : format === "mermaid" ? toMermaid(g) : JSON.stringify(g, null, 2);
}

/** The graph as a packet: the diagram (mermaid or dot) as the section, the graph itself as data. */
export function graphPacket(ctx: NavContext, opts: { level: GraphLevel; focus?: string | undefined; depth: number; format: GraphFormat }): Packet<GraphData> {
  const g = buildGraph(ctx, opts.level, opts.focus, opts.depth);
  const evidence: EvidenceSource[] = [];
  const edgeSources = new Set(ctx.store.listEdges(opts.level === "symbol" ? undefined : "imports").map((e) => e.provenance.source));
  for (const source of [...edgeSources].sort()) evidence.push({ source, confidence: 1 });
  const next: NextStep[] = [];
  if (opts.level === "module" && g.focus !== null) next.push({ tool: "deps", args: { file: g.focus } });
  if (opts.level === "symbol" && g.focus !== null) next.push({ tool: "callers", args: { target: displayTarget(g.focus) } });
  const where = g.focus === null ? "" : ` around ${opts.level === "symbol" ? displayTarget(g.focus) : g.focus || "(root)"} (depth ${g.depth})`;
  return {
    title: `${opts.level} graph${where}: ${g.nodes.length} nodes, ${g.edges.length} edges`,
    sections: [{ title: opts.format === "dot" ? "Graphviz dot" : opts.format === "mermaid" ? "Mermaid" : "JSON", priority: 1, lines: renderGraph(g, opts.format).split("\n") }],
    evidence,
    caveats: [
      STATIC_CAVEAT,
      opts.level === "symbol" ? "edges are resolved calls, instantiations and references between project symbols" : "edges are resolved imports between project modules; external packages are omitted",
    ],
    next,
    data: g,
  };
}
