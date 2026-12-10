import type { ProvenanceSource } from "../model.ts";

/**
 * Evidence packets: the one output contract shared by the CLI and the MCP server. Every operation
 * returns a packet; surfaces only render it (text with an optional token budget, or a JSON envelope).
 */

type Tool =
  | "index"
  | "symbol_search"
  | "outline"
  | "context"
  | "refs"
  | "callers"
  | "callees"
  | "path"
  | "slice"
  | "blast"
  | "check"
  | "guide"
  | "show"
  | "discover"
  | "deps"
  | "overview"
  | "map"
  | "compare"
  | "review"
  | "graph"
  | "audit";

type StepArgs = Record<string, string | number | boolean>;

/** A follow-up the reader can run verbatim. */
export interface NextStep {
  tool: Tool;
  args: StepArgs;
}

export interface Section {
  title: string;
  /** Most important lines first: compaction keeps a prefix of every section. */
  lines: string[];
  /** Under a tight budget, sections with lower priority are dropped first (default 0; ties drop later sections first). */
  priority?: number;
}

export interface EvidenceSource {
  source: ProvenanceSource;
  confidence: number;
}

export interface Packet<T = unknown> {
  title: string;
  sections: Section[];
  /** Provenance of the facts the packet is built from; empty for packets that state no facts. */
  evidence: EvidenceSource[];
  caveats: string[];
  next: NextStep[];
  data: T;
}

type Surface = "cli" | "mcp";

export const STATIC_CAVEAT = "static evidence from source and types, no runtime proof: dynamic dispatch, reflection and config-driven calls are not seen";
const MAX_NEXT = 6;
const LINE_STEPS = [40, 20, 10, 5, 3, 1];

export function estimateTokens(text: string): number {
  return Math.ceil(text.length / 4);
}

interface Confidence {
  /** high: every fact >= 0.95; medium: >= 0.7; low otherwise. */
  label: "high" | "medium" | "low";
  sources: ProvenanceSource[];
  min: number;
}

export function confidenceOf(evidence: readonly EvidenceSource[]): Confidence | null {
  if (evidence.length === 0) return null;
  const min = Math.min(...evidence.map((e) => e.confidence));
  const sources = [...new Set(evidence.map((e) => e.source))].sort();
  return { label: min >= 0.95 ? "high" : min >= 0.7 ? "medium" : "low", sources, min };
}

const SAFE_ARG = /^[\w./:@#,=+-]+$/;

function shellQuote(s: string): string {
  return SAFE_ARG.test(s) ? s : `'${s.replace(/'/g, "'\\''")}'`;
}

const CLI_FORMS: Record<Tool, (a: StepArgs) => (string | false | undefined)[]> = {
  index: () => ["index"],
  symbol_search: (a) => ["query", "symbol", String(a.query)],
  outline: (a) => ["outline", String(a.file)],
  context: (a) => ["context", String(a.target)],
  refs: (a) => ["refs", String(a.target), a.kind !== undefined && `--kind=${a.kind}`],
  callers: (a) => ["query", "callers", String(a.target), a.depth !== undefined && `--depth=${a.depth}`],
  callees: (a) => ["query", "callees", String(a.target), a.depth !== undefined && `--depth=${a.depth}`],
  path: (a) => ["query", "path", String(a.from), String(a.to)],
  slice: (a) => ["slice", String(a.target), `--${a.mode}`, a.effects === true && "--effects"],
  blast: (a) => ["blast", a.base !== undefined && `--base=${a.base}`, a.head !== undefined && `--head=${a.head}`],
  check: (a) => ["check", a.all === true && "--all", a.rule !== undefined && `--rule=${a.rule}`, a.newSince !== undefined && `--new-since=${a.newSince}`],
  guide: () => ["guide"],
  show: (a) => ["show", String(a.targets)],
  discover: (a) => ["discover", String(a.query), a.in !== undefined && `--in=${a.in}`, a.regex === true && "--regex", a.scope !== undefined && `--scope=${a.scope}`],
  deps: (a) => ["deps", String(a.file)],
  overview: (a) => ["overview", a.scope !== undefined && `--scope=${a.scope}`],
  map: (a) => ["map", a.focus !== undefined && `--focus=${a.focus}`, a.budget !== undefined && `--budget=${a.budget}`],
  compare: (a) => ["compare", String(a.a), String(a.b)],
  audit: (a) => ["audit", a.refresh === true && "--refresh"],
  graph: (a) => ["graph", a.level !== undefined && `--level=${a.level}`, a.focus !== undefined && `--focus=${a.focus}`],
  review: (a) => ["review", a.mode === "staged" && "--staged", a.mode === "branch" && "--all"],
};

export function renderStep(step: NextStep, surface: Surface): string {
  if (surface === "mcp") return `skim_${step.tool} ${JSON.stringify(step.args)}`;
  const words = CLI_FORMS[step.tool](step.args).filter((w): w is string => typeof w === "string");
  return ["skim", ...words.map(shellQuote)].join(" ");
}

function uniqueSteps(steps: readonly NextStep[], surface: Surface): string[] {
  return [...new Set(steps.map((s) => renderStep(s, surface)))].slice(0, MAX_NEXT);
}

interface Layout {
  /** Lines kept per section; Infinity keeps all. */
  perSection: number;
  /** Indexes of the sections dropped; summarized in one line. */
  dropped: ReadonlySet<number>;
}

function layout(packet: Packet, surface: Surface, l: Layout, extraCaveats: readonly string[]): string {
  const out = [`# ${packet.title}`];
  const c = confidenceOf(packet.evidence);
  if (c) out.push(`confidence: ${c.label} (${c.sources.join(", ")}; min ${c.min.toFixed(2)})`);
  for (const caveat of [...packet.caveats, ...extraCaveats]) out.push(`caveat: ${caveat}`);
  const shown = packet.sections.filter((_, i) => !l.dropped.has(i));
  for (const s of shown) {
    out.push("", `## ${s.title}`);
    const keep = Math.min(s.lines.length, l.perSection);
    out.push(...s.lines.slice(0, keep));
    if (keep < s.lines.length) out.push(`... ${s.lines.length - keep} lines omitted`);
  }
  if (shown.length < packet.sections.length) out.push("", `... ${packet.sections.length - shown.length} sections omitted`);
  const next = uniqueSteps(packet.next, surface);
  if (next.length > 0) out.push("", "Next:", ...next.map((n) => `  ${n}`));
  return out.join("\n");
}

/**
 * Text rendering. With a budget (in tokens, estimated as chars/4) the packet is compacted
 * deterministically: first every section is cut to a shrinking prefix, then trailing sections are
 * dropped; a caveat records the compaction. Header, caveats and Next lines are always kept.
 */
export function renderText(packet: Packet, surface: Surface, budget?: number): string {
  const none = new Set<number>();
  const full = layout(packet, surface, { perSection: Infinity, dropped: none }, []);
  if (budget === undefined || estimateTokens(full) <= budget) return full;
  const caveat = [`output compacted to fit a budget of ${budget} tokens; narrow the target or raise the budget for more`];
  let text = full;
  for (const perSection of LINE_STEPS) {
    text = layout(packet, surface, { perSection, dropped: none }, caveat);
    if (estimateTokens(text) <= budget) return text;
  }
  const dropOrder = packet.sections
    .map((s, i) => ({ i, priority: s.priority ?? 0 }))
    .sort((a, b) => a.priority - b.priority || b.i - a.i);
  const dropped = new Set<number>();
  for (const { i } of dropOrder) {
    dropped.add(i);
    text = layout(packet, surface, { perSection: 1, dropped }, caveat);
    if (estimateTokens(text) <= budget) break;
  }
  return text;
}

/** JSON rendering: the structured data with the packet's confidence, caveats and Next commands. */
export function envelope(packet: Packet, surface: Surface): object {
  return {
    title: packet.title,
    confidence: confidenceOf(packet.evidence),
    caveats: packet.caveats,
    next: uniqueSteps(packet.next, surface),
    data: packet.data,
  };
}
