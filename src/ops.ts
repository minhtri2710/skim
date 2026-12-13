import type { BlastReport } from "./blast/blast.ts";
import { defaultBase, revParse, type Revision } from "./blast/git.ts";
import { decideFindings } from "./decide/decide.ts";
import { GUIDE } from "./guide.ts";
import { indexWorkspace, type IndexReport } from "./index/indexer.ts";
import type { FindingFact, Provenance, SymbolFact } from "./model.ts";
import { isTypeScriptFamily, languageOf } from "./lang/registry.ts";
import { AST, symbolEvidence } from "./nav/context.ts";
import { deps } from "./nav/deps.ts";
import { discover } from "./nav/discover.ts";
import { inScope, workspaceFiles } from "./nav/files.ts";
import { repoMap } from "./nav/map.ts";
import { effectText, outline } from "./nav/outline.ts";
import { overview } from "./nav/overview.ts";
import { refs } from "./refs/refs.ts";
import { STATIC_CAVEAT, type EvidenceSource, type NextStep, type Packet, type Section } from "./output/packet.ts";
import { analyzeChange, baseFindings, diffFindings } from "./review/change.ts";
import { runAudit } from "./scan/audit.ts";
import { TERRAFORM_CAVEAT } from "./scan/iac.ts";
import { assess, type AssessedFinding } from "./rules/assess.ts";
import { runChecks } from "./rules/check.ts";
import { dynamicMemberTargets } from "./rules/unused.ts";
import { loadTriage, saveTriage, TRIAGE_FILE, TRIAGE_STATUSES, type TriageEntry, type TriageStatus } from "./rules/triage.ts";
import { matchesRule, SEVERITY_ORDER } from "./rules/rule.ts";
import { CallGraph } from "./slice/graph.ts";
import type { IntraSlice } from "./slice/stmt.ts";
import { neighborhood, queryHits, searchSymbols, type QueryHit, type SymbolHit } from "./slice/query.ts";
import { backwardSlice, DEFAULT_DEPTH, forwardSlice, type Slice } from "./slice/slice.ts";
import { loadStatementGrammars, NO_STATEMENTS_CAVEAT, SourceView } from "./slice/source.ts";
import type { Grammars } from "./lang/treesitter.ts";
import { displayTarget, lineTarget, normalizeFile, parseTarget, resolveTarget, TargetError } from "./slice/target.ts";
import type { Store } from "./store/db.ts";
import { loadWorkspace, type Workspace } from "./workspace/workspace.ts";

/**
 * Facts of one workspace, refreshed incrementally before every read. Every refresh reloads the workspace
 * file and .skim-rules.yaml, so a long-running MCP server sees edits to either.
 */
export class Session {
  private graphCache: CallGraph | undefined;
  private sourceCache: SourceView | undefined;
  private grammars: Grammars | undefined;
  private current: Workspace;
  private refreshing: Promise<unknown> = Promise.resolve();

  constructor(
    readonly root: string,
    readonly store: Store,
  ) {
    this.current = loadWorkspace(root);
  }

  get workspace(): Workspace {
    return this.current;
  }

  /** Refreshes run one at a time: a watcher and MCP tool calls share one session. */
  refresh(): Promise<IndexReport> {
    const run = this.refreshing.then(() => this.refreshNow());
    this.refreshing = run.catch(() => undefined);
    return run;
  }

  private async refreshNow(): Promise<IndexReport> {
    this.current = loadWorkspace(this.root);
    const report = await indexWorkspace(this.current, this.store);
    if (report.reextracted.length > 0 || report.removed.length > 0) {
      this.graphCache = undefined;
      this.sourceCache = undefined;
      // extraction left its compiler programs as garbage: collect them, off the indexing stack (the collector scans
      // stacks conservatively), before a read builds its own, so two programs never peak together
      if (report.reextracted.length > 0) {
        await new Promise((resolve) => setTimeout(resolve, 0));
        Bun.gc(true);
      }
    }
    return report;
  }

  get graph(): CallGraph {
    this.graphCache ??= new CallGraph(this.store);
    return this.graphCache;
  }

  /** Statement-level source access; loads the statement grammars on first use (most reads never need them). */
  async source(): Promise<SourceView> {
    this.grammars ??= await loadStatementGrammars();
    this.sourceCache ??= new SourceView(this.workspace, this.grammars);
    return this.sourceCache;
  }
}


function ev(p: Pick<Provenance, "source" | "confidence">): EvidenceSource {
  return { source: p.source, confidence: p.confidence };
}


function intraLines(s: IntraSlice): string[] {
  const lines = s.lines.map((l) => `${String(l.startLine).padStart(4)}${l.endLine !== l.startLine ? `-${l.endLine}` : ""} [${l.reason}] ${l.text}`);
  if (s.inputs.length > 0) lines.push(`inputs from outside: ${s.inputs.join(", ")}`);
  return lines;
}

// ---------------------------------------------------------------- index, search, outline

export function indexPacket(r: IndexReport): Packet<IndexReport> {
  return {
    title: "index",
    sections: [
      {
        title: "Summary",
        lines: [
          `files: ${r.scanned} scanned, ${r.reextracted.length} re-extracted, ${r.removed.length} removed`,
          `facts: ${r.symbols} symbols, ${r.edges} edges, ${r.effects} effects, ${r.entryPoints} entry points`,
          `services: ${r.services}, routes: ${r.routes}, cross-service links: ${r.links}`,
        ],
      },
      ...(r.reextracted.length > 0 ? [{ title: "Re-extracted", lines: r.reextracted }] : []),
      ...(r.removed.length > 0 ? [{ title: "Removed", lines: r.removed }] : []),
    ],
    evidence: [],
    caveats: [...r.warnings, ...r.caveats],
    next: [{ tool: "check", args: {} }, { tool: "guide", args: {} }],
    data: r,
  };
}

export function symbolSearch(session: Session, query: string, limit: number): Packet<SymbolHit[]> {
  const hits = searchSymbols(session.store, query, limit);
  const first = hits[0];
  return {
    title: `symbols matching "${query}"`,
    sections: [{ title: `Matches (${hits.length})`, lines: hits.length > 0 ? hits.map((h) => `${h.target}  [${h.kind}${h.exported ? ", exported" : ""}] lines ${h.lines}${h.signature ? `  ${h.signature}` : ""}`) : ["no matches"] }],
    evidence: hits.length > 0 ? [AST] : [],
    caveats: [],
    next: first ? [{ tool: "context", args: { target: first.target } }, { tool: "outline", args: { file: first.target.slice(0, first.target.lastIndexOf(":")) } }] : [],
    data: hits,
  };
}

// ---------------------------------------------------------------- context

interface ContextData {
  target: string;
  symbol: SymbolFact;
  entryPoints: { kind: string; detail: string; retryable: boolean }[];
  callers: QueryHit[];
  callees: QueryHit[];
  externalCalls: { target: string; lines: number[]; source: string; confidence: number }[];
  effects: { own: string[]; transitive: { effect: string; path: string[] }[] };
  flow: ReturnType<SourceView["flow"]>;
  slices: IntraSlice[];
}

export async function context(session: Session, targetText: string): Promise<Packet<ContextData>> {
  const { symbol, lines } = resolveTarget(session.store, session.workspace, targetText);
  const { graph, store } = session;
  const source = await session.source();
  const target = displayTarget(symbol.id);
  const evidence: EvidenceSource[] = [symbolEvidence(symbol.file)];
  const callers = neighborhood(graph, symbol.id, "callers", 1);
  const callees = neighborhood(graph, symbol.id, "callees", 1);
  for (const n of [...graph.neighbors(symbol.id, "callers"), ...graph.neighbors(symbol.id, "callees")]) evidence.push(ev(n.edge.provenance));
  const external = new Map<string, ContextData["externalCalls"][number]>();
  for (const e of store.edgesFrom(symbol.id)) {
    if ((e.kind !== "calls" && e.kind !== "instantiates") || graph.symbol(e.toId)) continue;
    const entry = external.get(e.toId) ?? { target: e.toId, lines: [], source: e.provenance.source, confidence: e.provenance.confidence };
    entry.lines.push(e.provenance.startLine);
    external.set(e.toId, entry);
    evidence.push(ev(e.provenance));
  }
  const own = graph.effectsOf(symbol.id);
  const transitive = graph.transitiveEffects(symbol.id, DEFAULT_DEPTH).filter((t) => t.effect.symbolId !== symbol.id);
  for (const t of [...own.map((effect) => ({ effect })), ...transitive]) evidence.push(ev(t.effect.provenance));
  const entryPoints = graph.entryPointsOf(symbol.id).map((e) => ({ kind: e.kind, detail: e.detail, retryable: e.retryable }));
  const flow = source.flow(symbol);
  const slices: IntraSlice[] = [];
  if (lines) for (let l = lines.start; l <= lines.end; l++) slices.push(...source.lineSlices(symbol, l));

  const isModule = symbol.kind === "module";
  const srcStart = isModule ? (lines?.start ?? 1) : symbol.range.startLine;
  const srcEnd = isModule ? (lines?.end ?? symbol.range.endLine) : symbol.range.endLine;
  const sections: Section[] = [
    {
      title: "Symbol",
      priority: 3,
      lines: [
        `${target}  [${symbol.kind}${symbol.exported ? ", exported" : ""}] lines ${symbol.range.startLine}-${symbol.range.endLine}`,
        ...(symbol.signature ? [`signature: ${symbol.signature}`] : []),
        ...entryPoints.map((e) => `entry point: ${e.kind} ${e.detail}${e.retryable ? " (retryable)" : ""}`),
      ],
    },
    { title: `Source ${lineTarget(symbol.file, srcStart, srcEnd)}`, lines: source.snippet(symbol.file, srcStart, srcEnd).split("\n"), priority: -2 },
    {
      title: "Flow",
      priority: -1,
      lines: flow.map((n) => {
        const parts = [n.reads.length > 0 && `reads ${n.reads.join(", ")}`, n.writes.length > 0 && `writes ${n.writes.join(", ")}`, n.calls.length > 0 && `calls ${n.calls.join(", ")}`].filter(Boolean);
        return `${"  ".repeat(n.depth)}${n.kind} L${n.startLine}${n.endLine !== n.startLine ? `-${n.endLine}` : ""}: ${n.label}${parts.length > 0 ? `  {${parts.join("; ")}}` : ""}`;
      }),
    },
    ...slices.map((s) => ({ title: `Statement slice of ${lineTarget(symbol.file, s.sink.startLine, s.sink.endLine)}: ${s.sink.text}`, lines: intraLines(s), priority: 2 })),
    {
      title: `Callers (${callers.length})`,
      lines: callers.length > 0 ? callers.map((h) => `${h.target}  via ${h.via!.kind}${h.via!.dispatch ? " (dispatch)" : ""} at line ${h.via!.line}`) : ["none in the project"],
    },
    {
      title: `Callees (${callees.length + external.size})`,
      lines: [
        ...callees.map((h) => `${h.target}  via ${h.via!.kind}${h.via!.dispatch ? " (dispatch)" : ""} at line ${h.via!.line}`),
        ...[...external.values()].map((x) => `${x.target}  at line${x.lines.length > 1 ? "s" : ""} ${x.lines.join(", ")} [${x.source} ${x.confidence}]`),
      ],
    },
    {
      title: "Effects",
      priority: 1,
      lines: [
        ...own.map((e) => `own: ${effectText(e)} at ${e.provenance.file}:${e.callSite.startLine} [${e.provenance.source} ${e.provenance.confidence}]`),
        ...transitive.map((t) => `via ${t.path.map(displayTarget).join(" -> ")}: ${effectText(t.effect)}`),
      ],
    },
  ].filter((s) => s.lines.length > 0);

  const next: NextStep[] = [];
  if (own.length + transitive.length > 0) next.push({ tool: "slice", args: { target, mode: "forward", effects: true } });
  next.push({ tool: "slice", args: { target, mode: "backward" } });
  if (callers.length > 0) next.push({ tool: "callers", args: { target, depth: 3 } });
  next.push({ tool: "outline", args: { file: symbol.file } });
  return {
    title: `context of ${target}`,
    sections,
    evidence,
    caveats: source.hasStatements(symbol.file) ? [STATIC_CAVEAT] : [STATIC_CAVEAT, NO_STATEMENTS_CAVEAT],
    next,
    data: {
      target,
      symbol,
      entryPoints,
      callers,
      callees,
      externalCalls: [...external.values()],
      effects: { own: own.map(effectText), transitive: transitive.map((t) => ({ effect: effectText(t.effect), path: t.path.map(displayTarget) })) },
      flow,
      slices,
    },
  };
}

// ---------------------------------------------------------------- graph queries

export function neighbors(session: Session, targetText: string, direction: "callers" | "callees", depth: number): Packet<QueryHit[]> {
  const { symbol } = resolveTarget(session.store, session.workspace, targetText);
  const target = displayTarget(symbol.id);
  const reached = session.graph.traverse(symbol.id, direction, depth);
  const hits = queryHits(session.graph, symbol.id, reached);
  const evidence = [AST, ...reached.flatMap((r) => (r.via ? [ev(r.via.edge.provenance)] : []))];
  const first = hits[0];
  return {
    title: `${direction} of ${target} (depth ${depth})`,
    sections: [
      {
        title: `${direction === "callers" ? "Callers" : "Callees"} (${hits.length})`,
        lines: hits.length > 0 ? hits.map((h) => `${"  ".repeat(h.depth - 1)}${h.target}  [${h.kind}] via ${h.via!.kind}${h.via!.dispatch ? " (dispatch)" : ""} at line ${h.via!.line}`) : ["none in the project"],
      },
    ],
    evidence,
    caveats: [STATIC_CAVEAT],
    next: [
      ...(first ? [{ tool: "context" as const, args: { target: first.target } }] : []),
      { tool: direction, args: { target, depth: depth + 1 } },
      { tool: "slice", args: { target, mode: direction === "callers" ? "backward" : "forward" } },
    ],
    data: hits,
  };
}

interface PathData {
  from: string;
  to: string;
  path: string[] | null;
}

export function callPath(session: Session, fromText: string, toText: string, depth: number): Packet<PathData> {
  const from = resolveTarget(session.store, session.workspace, fromText).symbol;
  const to = resolveTarget(session.store, session.workspace, toText).symbol;
  // breadth-first: the first time the target is reached is along a shortest path, whose steps were reached before it
  const reached = session.graph.traverse(from.id, "callees", depth);
  const found = reached.find((r) => r.id === to.id);
  const data = { from: displayTarget(from.id), to: displayTarget(to.id), path: found ? found.path.map(displayTarget) : null };
  const steps = found ? reached.filter((r) => found.path.includes(r.id) && r.via) : [];
  return {
    title: `call path ${data.from} -> ${data.to}`,
    sections: [{ title: "Path", lines: data.path ? data.path.map((t, i) => `${i === 0 ? "" : "-> "}${t}`) : [`no call path within depth ${depth}`] }],
    evidence: found ? [AST, ...steps.map((r) => ev(r.via!.edge.provenance))] : [],
    caveats: [STATIC_CAVEAT],
    next: found ? [{ tool: "slice", args: { target: data.from, mode: "forward", effects: true } }] : [{ tool: "callers", args: { target: data.to, depth: 3 } }],
    data,
  };
}

// ---------------------------------------------------------------- slices

export type SliceMode = "forward" | "backward" | "intra";

function sliceSections(slice: Slice): Section[] {
  return slice.entries.map((e) => {
    const lines = [`reason: ${e.reason}`];
    if (e.depth > 0) lines.push(`path: ${e.path.join(" -> ")}`);
    if (e.via) lines.push(`via ${e.via.kind}${e.via.dispatch ? " (dispatch)" : ""} at line ${e.via.line} [${e.via.source} ${e.via.confidence}]`);
    for (const fx of e.effects) {
      lines.push(`effect: ${fx.kind} ${fx.operation} ${fx.target} at ${fx.at} [${fx.provenance.source} ${fx.provenance.confidence}]`);
      if (fx.intra) lines.push(...intraLines(fx.intra).map((l) => `  ${l}`));
    }
    if (!e.effects.some((fx) => fx.intra)) lines.push(...e.snippet.split("\n"));
    return { title: `${e.target} [${e.kind}] lines ${e.range.startLine}-${e.range.endLine}, depth ${e.depth}`, lines };
  });
}

export async function slice(session: Session, targetText: string, mode: SliceMode, depth: number, effects: boolean): Promise<Packet<Slice | { target: string; slices: IntraSlice[] }>> {
  const { symbol, lines } = resolveTarget(session.store, session.workspace, targetText);
  const { graph } = session;
  const source = await session.source();
  if (mode === "intra") {
    if (!lines) throw new TargetError("an intra slice needs a <relpath>:<line> target");
    if (!source.hasStatements(symbol.file)) throw new TargetError(`no intra slice for ${symbol.file}: ${NO_STATEMENTS_CAVEAT}`);
    const slices: IntraSlice[] = [];
    for (let l = lines.start; l <= lines.end; l++) slices.push(...source.lineSlices(symbol, l));
    if (slices.length === 0) throw new TargetError(`no call starts on ${lineTarget(symbol.file, lines.start, lines.end)}`);
    const target = lineTarget(symbol.file, lines.start, lines.end);
    return {
      title: `intra slice of ${target}`,
      sections: slices.map((s) => ({ title: `${lineTarget(symbol.file, s.sink.startLine, s.sink.endLine)}: ${s.sink.text}`, lines: intraLines(s) })),
      evidence: [symbolEvidence(symbol.file), { source: isTypeScriptFamily(languageOf(symbol.file)) ? "type" : "scope", confidence: 1 }],
      caveats: [STATIC_CAVEAT, "statement slice inside one function: values from callers enter through parameters, values from module scope are listed as inputs"],
      next: [{ tool: "context", args: { target: displayTarget(symbol.id) } }, { tool: "slice", args: { target: displayTarget(symbol.id), mode: "backward" } }],
      data: { target, slices },
    };
  }
  const result = mode === "forward" ? forwardSlice(graph, source, symbol.id, depth, effects) : backwardSlice(graph, source, symbol.id, depth);
  const evidence: EvidenceSource[] = [AST];
  for (const e of result.entries) {
    if (e.via) evidence.push({ source: e.via.source, confidence: e.via.confidence });
    for (const fx of e.effects) evidence.push(ev(fx.provenance));
  }
  const next: NextStep[] = [];
  if (mode === "forward") {
    next.push({ tool: "slice", args: { target: result.start, mode: "backward" } });
    for (const e of result.entries) if (e.effects.length > 0 && e.target !== result.start) next.push({ tool: "context", args: { target: e.target } });
  } else {
    for (const e of result.entries) if (e.entryPoints.length > 0) next.push({ tool: "slice", args: { target: e.target, mode: "forward", effects: true } });
    next.push({ tool: "context", args: { target: result.start } });
  }
  const caveats = [STATIC_CAVEAT];
  if (mode === "forward") caveats.push("branches without side effects are pruned");
  if (effects && result.entries.some((e) => !source.hasStatements(e.file))) caveats.push(NO_STATEMENTS_CAVEAT);
  if (result.entries.length === 1) caveats.push(mode === "forward" ? "no side effect is reachable from this symbol" : "no project caller found");
  return {
    title: `${mode} slice from ${result.start} (${result.entries.length} symbols)`,
    sections: sliceSections(result),
    evidence,
    caveats,
    next,
    data: result,
  };
}

// ---------------------------------------------------------------- blast

/** Before and after of a changed signature; with all, also the one signature of an added, removed or unchanged symbol. */
export function signatureLines(sig: { before: string | null; after: string | null }, all = false): string[] {
  if (sig.before !== null && sig.after !== null && sig.before !== sig.after) return [`signature: ${sig.before}`, `       -> ${sig.after}`];
  if (!all) return [];
  if (sig.after) return [`signature: ${sig.after}`];
  return sig.before ? [`signature was: ${sig.before}`] : [];
}

/** Base commit of a change: the given ref, else the merge-base with origin/main or main, else HEAD~1. */
export function resolveBase(session: Session, baseRef: string | undefined): string {
  return baseRef === undefined ? defaultBase(session.root) : revParse(session.root, baseRef);
}

function headRevision(session: Session, headRef: string | undefined): Revision {
  return headRef === undefined ? { kind: "worktree" } : { kind: "commit", sha: revParse(session.root, headRef) };
}

export async function blast(session: Session, baseRef: string | undefined, headRef: string | undefined): Promise<Packet<BlastReport>> {
  const { report } = await analyzeChange(session, resolveBase(session, baseRef), headRevision(session, headRef), false);
  return blastPacket(report);
}

export function blastSections(report: BlastReport): Section[] {
  return [
    {
      title: "Summary",
      lines: [
        `${report.classification}: ${report.changedFiles.length} source files, ${report.symbols.length} symbols changed, ${report.entryPoints.length} entry points changed${report.links.length > 0 ? `, ${report.links.length} cross-service contracts broken` : ""}`,
        ...report.changedFiles,
      ],
    },
    ...report.links.map((l) => ({
      title: `${l.classification} ${l.change} ${l.subject}`,
      lines: [`- ${l.reason}`, ...l.consumers.map((c) => `consumer: ${c.service} ${c.target} at ${c.at}`)],
    })),
    ...report.entryPoints.map((e) => ({ title: `${e.classification} entry point ${e.change}: ${e.kind} ${e.detail}`, lines: [`handler: ${e.target}`] })),
    ...report.symbols.map((c) => ({
      title: `${c.classification} ${c.change} ${c.target} [${c.kind}${c.exported ? ", exported" : ""}]`,
      lines: [
        `changed lines: ${c.lines}`,
        ...c.reasons.map((r) => `- ${r}`),
        ...signatureLines(c.signature),
        ...(c.externalDependents.length > 0 ? [`used by: ${c.externalDependents.join(", ")}`] : []),
        ...c.entryPoints.map((e) => `entry: ${e.detail}${e.retryable ? " (retryable)" : ""} via ${e.path.join(" -> ")}`),
        ...c.effects.transitive.map((e) => `effect: ${e.kind} ${e.operation} ${e.target}`),
        ...c.effects.added.map((e) => `+ effect: ${e.kind} ${e.operation} ${e.target}`),
        ...c.effects.removed.map((e) => `- effect: ${e.kind} ${e.operation} ${e.target}`),
      ],
    })),
  ];
}

export function blastNext(report: BlastReport): NextStep[] {
  const next: NextStep[] = [];
  for (const l of report.links) for (const c of l.consumers) next.push({ tool: "context", args: { target: c.at } });
  for (const c of report.symbols) {
    if (c.classification === "SAFE") continue;
    if (c.change === "removed") {
      for (const d of c.externalDependents) next.push({ tool: "context", args: { target: d } });
    } else if (c.classification === "BREAKING") {
      next.push({ tool: "callers", args: { target: c.target, depth: 2 } });
    } else {
      next.push({ tool: "slice", args: { target: c.target, mode: c.effects.transitive.length > 0 ? "forward" : "backward" } });
    }
  }
  next.push({ tool: "check", args: {} });
  return next;
}

export const BASE_CAVEAT = "the base revision is analyzed with the currently installed node_modules";

/** Short label of a revision for titles: 12 hex digits of a sha, or the label itself. */
export function shortRev(label: string): string {
  return /^[0-9a-f]{40}$/.test(label) ? label.slice(0, 12) : label;
}

function blastPacket(report: BlastReport): Packet<BlastReport> {
  return {
    title: `blast radius ${shortRev(report.base)}..${shortRev(report.head)}: ${report.classification}`,
    sections: blastSections(report),
    evidence: [{ source: "git", confidence: 1 }, AST, { source: "type", confidence: 1 }],
    caveats: [STATIC_CAVEAT, BASE_CAVEAT],
    next: blastNext(report),
    data: report,
  };
}

// ---------------------------------------------------------------- check

interface CheckData {
  findings: AssessedFinding[];
  hidden: { rejected: number; triaged: number; filtered: number };
}

interface CheckOptions {
  rule?: string;
  hideRejected: boolean;
  newSince?: string;
  /** Also show triaged findings, with their status. */
  all?: boolean;
  /** Only findings this owner (exact, case-insensitive: "@org/team", "alice@example.com", a blame author) owns. */
  owner?: string;
  minRisk?: number;
}

/** Findings that fail a gate: errors without a triage decision. */
export function openErrors(findings: readonly AssessedFinding[]): AssessedFinding[] {
  return findings.filter((f) => f.severity === "error" && f.triage === null);
}

interface PathStep {
  target: string;
  at: string;
}

/**
 * Static rules; with decision.enabled, the decision model judges each finding without a current cached verdict
 * first. With newSince, only findings the revision did not have are reported (its findings come from the cached
 * revision index that blast builds).
 */
export async function check(session: Session, opts: CheckOptions): Promise<Packet<CheckData>> {
  const { decision } = session.workspace.config;
  const current = await runChecks(session.workspace, session.store, session.workspace.root, session.graph);
  const since = opts.newSince === undefined ? undefined : revParse(session.root, opts.newSince);
  const scoped = since === undefined ? current : diffFindings(await baseFindings(session, since), current).introduced;
  const all = scoped.filter((f) => matchesRule(f, opts.rule));
  if (decision.enabled) await decideFindings(all, session.store, session.workspace, await session.source(), decision);
  // with the decision model off, stored verdicts are ignored too: the output is static only
  const assessed = assess(all, { ws: session.workspace, store: session.store, graph: session.graph, source: await session.source(), decisionEnabled: decision.enabled });
  const owner = opts.owner?.toLowerCase();
  const selected = assessed.filter((f) => (owner === undefined || (f.owner?.owners ?? []).some((o) => o.toLowerCase() === owner)) && f.risk >= (opts.minRisk ?? 0));
  // a stale verdict judged different evidence, so it never hides a finding
  const unrejected = selected.filter((f) => !(opts.hideRejected && f.verdict?.verdict === "rejected" && !f.verdict.stale));
  const shown = opts.all === true ? unrejected : unrejected.filter((f) => f.triage === null);
  const evidence: EvidenceSource[] = [{ source: "rule", confidence: 1 }];
  const next: NextStep[] = [];
  const sections: Section[] = shown.map((f) => {
    const e = f.evidence as { path?: PathStep[]; entryPoint?: { target: string }; effect?: { provenance: EvidenceSource }; provenance?: EvidenceSource; members?: string[]; steps?: string[] };
    if (e.effect) evidence.push(e.effect.provenance);
    if (e.provenance) evidence.push({ source: e.provenance.source, confidence: e.provenance.confidence });
    if (f.verdict && !f.verdict.stale) evidence.push(ev(f.verdict.provenance));
    const lines = [f.message];
    if (e.path && e.path.length > 0) lines.push(`path: ${e.path.map((p) => `${p.target} (${p.at})`).join(" -> ")}`);
    if (e.steps && e.steps.length > 0) lines.push(`flow: ${e.steps.join(" -> ")}`);
    if (f.verdict) {
      const v = f.verdict;
      lines.push(`decision: ${v.verdict} P(real)=${v.probability.toFixed(2)} by ${v.model}${v.stale ? " (stale: judged different evidence)" : ""}`);
    }
    const owner = f.owner ? `${f.owner.owners.join(" ")} (${f.owner.source === "codeowners" ? f.owner.detail : `git blame, ${f.owner.detail}`})` : "none";
    lines.push(`risk: ${f.risk} (${f.reachable ? "reachable from an entry point" : "not reached from an entry point"}); owner: ${owner}`);
    if (f.triage) lines.push(`triage: ${f.triage.status}${f.triage.by ? ` by ${f.triage.by}` : ""}${f.triage.note ? `: ${f.triage.note}` : ""}`);
    lines.push(`id: ${f.id}`);
    if (e.entryPoint) next.push({ tool: "slice", args: { target: e.entryPoint.target, mode: "forward", effects: true } });
    else if (e.members) next.push({ tool: "outline", args: { file: e.members[0]! } });
    // reading a secret's line would print the value the finding redacts
    else if (f.ruleId.startsWith("secrets:")) {}
    else next.push({ tool: "context", args: { target: lineTarget(f.location.file, f.location.startLine) } });
    return { title: `${f.severity} ${f.ruleId} ${lineTarget(f.location.file, f.location.startLine)}${f.triage ? ` [${f.triage.status}]` : ""}`, lines };
  });
  const counts = (["error", "warning", "note"] as const).map((s) => `${shown.filter((f) => f.severity === s).length} ${s}`);
  const hidden = { rejected: selected.length - unrejected.length, triaged: unrejected.length - shown.length, filtered: assessed.length - selected.length };
  const caveats = [STATIC_CAVEAT];
  if (decision.enabled) caveats.push("verdicts are probabilities from a decision model over static evidence");
  else if (opts.hideRejected) caveats.push("hide-rejected has no effect: the decision model is off (decision.enabled in .skim-rules.yaml)");
  if (hidden.rejected > 0) caveats.push(`${hidden.rejected} finding(s) hidden as rejected by the decision model`);
  if (hidden.triaged > 0) caveats.push(`${hidden.triaged} triaged finding(s) hidden (${TRIAGE_FILE}); --all shows them`);
  if (hidden.filtered > 0) caveats.push(`${hidden.filtered} finding(s) outside the owner or risk filter`);
  caveats.push("risk = severity weight x reachability from entry points (1, else 0.5) x confidence (decision P(real) when judged); a ranking, not a probability");
  if (shown.some((f) => f.ruleId.startsWith("iac:tf-"))) caveats.push(TERRAFORM_CAVEAT);
  if (shown.some((f) => f.ruleId.startsWith("secrets:"))) caveats.push("secret values are redacted to their first 4 characters and length");
  const { unusedClassMember, unusedEnumMember } = session.workspace.config;
  const dynamic = unusedClassMember || unusedEnumMember ? dynamicMemberTargets(session.store) : [];
  if (dynamic.length > 0) caveats.push(`unused members not checked in ${dynamic.length} class(es) or enum(s) read by a computed member name: ${dynamic.map(displayTarget).join(", ")}`);
  if (since !== undefined) caveats.push(`only findings absent at ${shortRev(since)} (${current.length - scoped.length} existing finding(s) not shown); ${BASE_CAVEAT}`);
  return {
    title: `check: ${shown.length} ${since === undefined ? "" : "new "}findings (${counts.join(", ")})${opts.rule ? ` for rule ${opts.rule}` : ""}`,
    sections: sections.length > 0 ? sections : [{ title: "Findings", lines: ["no findings"] }],
    evidence,
    caveats,
    next,
    data: { findings: shown, hidden },
  };
}

// ---------------------------------------------------------------- triage

interface TriageData {
  id: string;
  ruleId: string;
  status: TriageStatus | "open";
  file: string;
}

/**
 * Records a triage decision for the single current finding whose id starts with prefix in .skim-triage.yaml
 * (status "open" removes it). The only command that writes a project file.
 */
export async function triage(session: Session, opts: { prefix: string; status: string; note: string; by?: string }): Promise<Packet<TriageData>> {
  if (!(TRIAGE_STATUSES as readonly string[]).includes(opts.status) && opts.status !== "open") {
    throw new TargetError(`unknown triage status "${opts.status}"; use ${[...TRIAGE_STATUSES, "open"].join(", ")}`);
  }
  const entries = loadTriage(session.root);
  const prefix = opts.prefix.toLowerCase();
  const current = await runChecks(session.workspace, session.store, session.workspace.root, session.graph);
  // triaged findings that no longer exist can still be reopened
  const ids = [...new Set([...current.map((f) => f.id), ...entries.keys()])].filter((id) => id.startsWith(prefix));
  if (prefix.length < 4 || ids.length !== 1) {
    throw new TargetError(prefix.length < 4 ? "give at least 4 characters of the finding id" : ids.length === 0 ? `no finding id starts with ${prefix}; skim check --all lists them` : `${ids.length} finding ids start with ${prefix}; give more characters`);
  }
  const id = ids[0]!;
  const finding = current.find((f) => f.id === id);
  if (opts.status === "open") entries.delete(id);
  else {
    const entry: TriageEntry = { id, status: opts.status as TriageStatus, note: opts.note, ...(opts.by !== undefined ? { by: opts.by } : {}) };
    entries.set(id, entry);
  }
  saveTriage(session.root, entries.values());
  const where = finding ? `${finding.ruleId} ${lineTarget(finding.location.file, finding.location.startLine)}` : "a finding that no longer exists";
  return {
    title: `triage: ${id.slice(0, 12)} ${opts.status === "open" ? "reopened" : `marked ${opts.status}`}`,
    sections: [{ title: "Finding", lines: [where, `id: ${id}`, `written to ${TRIAGE_FILE}; commit it to share the decision`] }],
    evidence: [{ source: "rule", confidence: 1 }],
    caveats: [],
    next: [{ tool: "check", args: { all: true } }],
    data: { id, ruleId: finding?.ruleId ?? "", status: opts.status as TriageStatus | "open", file: TRIAGE_FILE },
  };
}

// ---------------------------------------------------------------- audit

interface AuditData {
  packages: number;
  lockfiles: string[];
  requests: { batch: number; vulns: number };
  findings: FindingFact[];
}

/**
 * Queries OSV for the locked packages (the only network use besides the opt-in decision model), caches the
 * results under .skim/osv, and reports the vulnerability findings with reachability.
 */
export async function audit(session: Session, refresh: boolean): Promise<Packet<AuditData>> {
  const run = await runAudit(session.workspace, refresh);
  const all = await runChecks(session.workspace, session.store, session.workspace.root, session.graph);
  const findings = all.filter((f) => f.ruleId.startsWith("vuln:")).sort((a, b) => SEVERITY_ORDER[a.severity] - SEVERITY_ORDER[b.severity]);
  const reach = (f: FindingFact) => (f.evidence as { reachability: string }).reachability;
  const lockfiles = [...new Set(run.packages.map((p) => p.file))].sort();
  const sections: Section[] = [
    {
      title: "Summary",
      priority: 5,
      lines: [
        `${run.packages.length} locked packages in ${lockfiles.length} lockfiles: ${lockfiles.join(", ") || "none found"}`,
        `${findings.length} vulnerabilities, ${findings.filter((f) => reach(f) === "reachable").length} reachable from entry points`,
        `OSV requests: ${run.stats.batchRequests} batch, ${run.stats.vulnRequests} records${run.oldestFetch ? `; oldest cached result ${run.oldestFetch.slice(0, 10)}` : ""}`,
      ],
    },
    ...findings.map((f) => ({
      title: `${f.severity} ${f.ruleId} ${lineTarget(f.location.file, f.location.startLine)}`,
      priority: reach(f) === "reachable" ? 4 : 2,
      lines: [f.message, `details: ${(f.evidence as { osv: { url: string } }).osv.url}`],
    })),
  ];
  const importers = findings.flatMap((f) => (reach(f) === "reachable" ? (f.evidence as { importers: string[] }).importers : []));
  return {
    title: `audit: ${findings.length} vulnerable package versions (${findings.filter((f) => f.severity === "error").length} high or critical)`,
    sections,
    evidence: [{ source: "scan", confidence: 1 }],
    caveats: [
      "uses the network: OSV (SKIM_OSV_URL or https://api.osv.dev); skim check reports these findings from the cache without network",
      "reachability is by import: a package counts as reachable when entry points reach code in a module that imports it, not a specific vulnerable function",
      ...(refresh ? [] : ["cached OSV results are reused; --refresh queries again"]),
    ],
    next: [...new Set(importers)].slice(0, 2).map((file) => ({ tool: "deps" as const, args: { file } })),
    data: { packages: run.packages.length, lockfiles, requests: { batch: run.stats.batchRequests, vulns: run.stats.vulnRequests }, findings },
  };
}

// ---------------------------------------------------------------- explore

export const EXPLORE_DEPTHS = ["brief", "deep"] as const;
export type ExploreDepth = (typeof EXPLORE_DEPTHS)[number];
/** Token budget of an explore answer when none is given. */
export const EXPLORE_BUDGET: Record<ExploreDepth, number> = { brief: 2048, deep: 6144 };
const EXPLORE_SYMBOLS: Record<ExploreDepth, number> = { brief: 8, deep: 25 };
const EXPLORE_MATCHES: Record<ExploreDepth, number> = { brief: 1, deep: 2 };
/** The sections of a context packet kept for a search match: what it is, who calls it, what it calls and touches. */
const MATCH_SECTIONS = /^(Symbol|Callers|Callees|Effects)\b/;

interface ExploreOptions {
  query: string | undefined;
  scope: string;
  depth: ExploreDepth;
  /** The answer's token budget: the repo map gets a share of it. */
  budget: number;
}

interface ExploreData {
  kind: "repo" | "file" | "symbol" | "search";
  query: string | null;
  scope: string;
  /** The data of each packet the answer combines, by name. */
  parts: Record<string, unknown>;
}

/** One packet of a combined answer; weight raises its sections' priority, so compaction drops the lighter parts first. */
interface Part {
  name: string;
  packet: Packet;
  weight: number;
  keep?: (s: Section) => boolean;
}

function combine(title: string, kind: ExploreData["kind"], opts: ExploreOptions, parts: readonly Part[]): Packet<ExploreData> {
  return {
    title,
    sections: parts.flatMap((p) => p.packet.sections.filter((s) => p.keep?.(s) ?? true).map((s) => ({ ...s, title: `${p.name}: ${s.title}`, priority: (s.priority ?? 0) + p.weight }))),
    evidence: parts.flatMap((p) => p.packet.evidence),
    caveats: [...new Set(parts.flatMap((p) => p.packet.caveats))],
    next: parts.flatMap((p) => p.packet.next),
    data: { kind, query: opts.query ?? null, scope: opts.scope, parts: Object.fromEntries(parts.map((p) => [p.name, p.packet.data])) },
  };
}

/** The symbol a query names: a target, or the one symbol (in scope) whose name it is exactly; undefined for a search. */
function exploredSymbol(session: Session, query: string, scope: string): SymbolFact | undefined {
  if (query.includes(":")) {
    let file: string | undefined;
    try {
      file = parseTarget(query, session.workspace).file;
    } catch {
      file = undefined;
    }
    // a target in an indexed file is meant as one: a misspelled name fails with the file's candidates
    if (file !== undefined && session.store.getFile(file)) return resolveTarget(session.store, session.workspace, query).symbol;
  }
  const hits = searchSymbols(session.store, query, 50).filter((h) => inScope(h.target.slice(0, h.target.lastIndexOf(":")), scope));
  const exact = hits.filter((h) => h.target.slice(h.target.lastIndexOf(":") + 1).split(".").at(-1) === query);
  const only = exact.length === 1 ? exact[0] : hits.length === 1 ? hits[0] : undefined;
  return only && resolveTarget(session.store, session.workspace, only.target).symbol;
}

/** Exported symbols of a file by direct callers, with their own and transitive side effects. */
function exportedSymbols(session: Session, file: string, depth: ExploreDepth): Packet {
  const { graph } = session;
  const rows = session.store
    .listSymbols(file)
    .filter((s) => s.exported && s.kind !== "module")
    .map((s) => {
      const callers = graph.neighbors(s.id, "callers");
      const effects = [...new Set([...graph.effectsOf(s.id).map(effectText), ...graph.transitiveEffects(s.id, DEFAULT_DEPTH).map((t) => effectText(t.effect))])];
      return { target: displayTarget(s.id), kind: s.kind, callers: callers.length, effects, evidence: callers.map((n) => ev(n.edge.provenance)) };
    })
    .sort((a, b) => b.callers - a.callers || (a.target < b.target ? -1 : 1));
  const shown = rows.slice(0, EXPLORE_SYMBOLS[depth]);
  return {
    title: `exported symbols of ${file}`,
    sections: [
      {
        title: `Exported symbols by callers (${rows.length})`,
        lines: shown.length > 0 ? shown.map((r) => `${r.target}  [${r.kind}] ${r.callers} caller${r.callers === 1 ? "" : "s"}${r.effects.length > 0 ? `; effects: ${r.effects.join(", ")}` : ""}`) : ["no exported symbols"],
      },
    ],
    evidence: [symbolEvidence(file), ...shown.flatMap((r) => r.evidence)],
    caveats: rows.length > shown.length ? [`${rows.length - shown.length} less-called exported symbols not shown`] : [],
    next: shown[0] ? [{ tool: "context", args: { target: shown[0].target } }, { tool: "callers", args: { target: shown[0].target, depth: 2 } }] : [],
    data: shown.map(({ evidence: _, ...r }) => r),
  };
}

/**
 * One entry point for navigation, in a single refreshed session: no query gives a brief of the repository or a
 * directory (overview and repo map) or of a file (outline, imports and dependents, exported symbols by callers and
 * effects); a query naming one symbol (a target, or the only symbol of that name) gives its context, with its
 * references and its file's imports when deep; any other query gives the discover matches, a repo map around them
 * and the callers, callees and effects of the best matches.
 */
export async function explore(session: Session, opts: ExploreOptions): Promise<Packet<ExploreData>> {
  const scope = opts.scope === "" ? "" : normalizeFile(opts.scope, session.workspace).replace(/\/+$/, "");
  const o = { ...opts, scope };
  const query = opts.query?.trim() || undefined;
  const mapBudget = Math.max(256, Math.floor(opts.budget / 2));
  if (query === undefined) {
    if (scope !== "" && workspaceFiles(session.workspace).includes(scope)) {
      const parts: Part[] = [{ name: "outline", packet: outline(session, scope), weight: 10 }];
      if (session.store.getFile(scope)) parts.push({ name: "deps", packet: deps(session, scope), weight: 0 }, { name: "exports", packet: exportedSymbols(session, scope, opts.depth), weight: 5 });
      return combine(`explore ${scope}`, "file", o, parts);
    }
    const indexed = session.store.listFiles().filter((f) => inScope(f.path, scope) && session.store.listSymbols(f.path).length > 0).map((f) => f.path);
    const parts: Part[] = [{ name: "overview", packet: overview(session, scope), weight: 10 }];
    if (indexed.length > 0) parts.push({ name: "map", packet: repoMap(session, scope === "" ? undefined : indexed.join(","), mapBudget), weight: 0 });
    return combine(`explore ${scope || "the repository"}`, "repo", o, parts);
  }
  const symbol = exploredSymbol(session, query, scope);
  if (symbol) {
    const target = displayTarget(symbol.id);
    const parts: Part[] = [{ name: "context", packet: await context(session, query.includes(":") ? query : target), weight: 10 }];
    if (opts.depth === "deep") parts.push({ name: "refs", packet: await refs(session, target, "all"), weight: 0 }, { name: "deps", packet: deps(session, symbol.file), weight: -5 });
    return combine(`explore ${target}`, "symbol", o, parts);
  }
  const found = await discover(session, query, { in: "all", regex: false, scope });
  const top = found.data.symbols.slice(0, EXPLORE_MATCHES[opts.depth]).map((h) => h.target);
  const parts: Part[] = [{ name: "discover", packet: found, weight: 10 }];
  for (const t of top) parts.push({ name: `match ${t}`, packet: await context(session, t), weight: 0, keep: (s) => MATCH_SECTIONS.test(s.title) });
  if (top.length > 0) parts.push({ name: "map", packet: repoMap(session, top.join(","), Math.floor(mapBudget / 2)), weight: -10 });
  return combine(`explore "${query}"${scope ? ` under ${scope}` : ""}`, "search", o, parts);
}

// ---------------------------------------------------------------- guide

export function guide(): Packet<{ guide: string }> {
  return { title: "skim guide", sections: [{ title: "Usage", lines: GUIDE.trimEnd().split("\n") }], evidence: [], caveats: [], next: [], data: { guide: GUIDE } };
}
