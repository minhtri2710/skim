import { git, GitError, repoOf } from "../git.ts";
import { pathMap, untrackedFiles } from "../blast/git.ts";
import { isSyntaxLanguage, isTypeScriptFamily } from "../lang/registry.ts";
import { REF_LANGUAGES } from "../lang/occurrences.ts";
import type { ProvenanceSource, SymbolFact } from "../model.ts";
import { estimateTokens, renderText, type EvidenceSource, type NextStep, type Packet, type Section } from "../output/packet.ts";
import { displayTarget, normalizeFile, resolveTarget, TargetError } from "../slice/target.ts";
import type { NavContext } from "./context.ts";

/**
 * aider-style repo map: files ranked by PageRank over the references between them, each with the signatures of its
 * most referenced symbols, filled in rank order until a token budget is used.
 */

export const DEFAULT_MAP_BUDGET = 1024;
/** Below the usual 0.85: shorter walks keep a focused map on the focus and its direct neighbors. */
const DAMPING = 0.7;
const ITERATIONS = 50;
const SYMBOLS_PER_FILE = 8;
/** Edges that stand for one use of a symbol, for languages without reference facts. */
const USE_EDGES = new Set(["calls", "instantiates", "references", "reads"]);

interface MapSymbol {
  target: string;
  kind: string;
  signature: string;
  /** Rank-weighted references from other files. */
  score: number;
}

interface MapFile {
  file: string;
  rank: number;
  symbols: MapSymbol[];
}

interface MapData {
  focus: string[];
  /** What the ranking is personalized toward. */
  personalization: "focus" | "changed" | "none";
  budget: number;
  files: MapFile[];
  /** Ranked files left out by the budget. */
  omitted: number;
}

const fileOfId = (id: string): string | null => (id.startsWith("ext:") || id.startsWith("unresolved:") || !id.includes("#") ? null : id.slice(0, id.indexOf("#")));
/** Rank rounded for comparisons, so files equal up to float noise tie and fall back to their path. */
const rounded = (x: number): number => Math.round(x * 1e12) / 1e12;

/** Working-tree changes (staged, unstaged and untracked) as logical paths; empty outside git or without a HEAD. */
function changedFiles(ctx: NavContext): string[] {
  try {
    const repo = repoOf(ctx.workspace.root);
    const paths = pathMap(ctx.workspace, repo);
    const scope = paths.dirs.includes("") ? [] : ["--", ...paths.dirs];
    const tracked = git(repo.top, ["-c", "core.quotepath=off", "diff", "--name-only", "-z", "--no-renames", "HEAD", ...scope])
      .split("\0")
      .filter((f) => f !== "")
      .map((f) => paths.toLogical(f))
      .filter((f): f is string => f !== null);
    return [...new Set([...tracked, ...untrackedFiles(repo, paths)])].sort();
  } catch (err) {
    if (err instanceof GitError) return [];
    throw err;
  }
}

/** Deterministic personalized PageRank: fixed damping and iteration count; dangling rank goes to the personalization. */
function pageRank(nodes: readonly string[], out: ReadonlyMap<string, ReadonlyMap<string, number>>, personal: ReadonlyMap<string, number>): Map<string, number> {
  const index = new Map(nodes.map((n, i) => [n, i]));
  const p = nodes.map((n) => personal.get(n) ?? 0);
  const adj = nodes.map((n) => {
    const targets = [...(out.get(n) ?? new Map<string, number>()).entries()].sort((a, b) => (a[0] < b[0] ? -1 : 1));
    const total = targets.reduce((s, [, w]) => s + w, 0);
    return { total, targets: targets.map(([t, w]) => ({ to: index.get(t)!, w })) };
  });
  let rank = [...p];
  for (let it = 0; it < ITERATIONS; it++) {
    const next = p.map((x) => (1 - DAMPING) * x);
    let dangling = 0;
    for (let i = 0; i < nodes.length; i++) {
      const a = adj[i]!;
      if (a.total === 0) {
        dangling += rank[i]!;
        continue;
      }
      for (const { to, w } of a.targets) next[to]! += (DAMPING * rank[i]! * w) / a.total;
    }
    for (let i = 0; i < nodes.length; i++) next[i]! += DAMPING * dangling * p[i]!;
    rank = next;
  }
  return new Map(nodes.map((n, i) => [n, rank[i]!]));
}

export function repoMap(ctx: NavContext, focusText: string | undefined, budget: number = DEFAULT_MAP_BUDGET): Packet<MapData> {
  const store = ctx.store;
  const files = store.listFiles();
  const language = new Map(files.map((f) => [f.path, f.language]));
  const symbols = store.listSymbols();
  const nodes = [...new Set(symbols.filter((s) => s.kind === "module").map((s) => s.file))].sort();
  const isNode = new Set(nodes);
  const hasRefs = (file: string) => {
    const l = language.get(file) ?? null;
    return isTypeScriptFamily(l) || (isSyntaxLanguage(l) && REF_LANGUAGES.has(l));
  };

  // facts between files: per (from, to) the count and summed confidence; per symbol the files that use it
  const pairs = new Map<string, { n: number; conf: number }>();
  const users = new Map<string, Map<string, number>>();
  const sources = new Map<ProvenanceSource, number>();
  const use = (from: string, toId: string, source: ProvenanceSource, confidence: number, symbolUse: boolean) => {
    const to = fileOfId(toId);
    if (to === null || to === from || !isNode.has(from) || !isNode.has(to)) return;
    const key = `${from}\0${to}`;
    const pair = pairs.get(key) ?? { n: 0, conf: 0 };
    pair.n += 1;
    pair.conf += confidence;
    pairs.set(key, pair);
    sources.set(source, Math.min(sources.get(source) ?? 1, confidence));
    if (symbolUse) {
      const u = users.get(toId) ?? new Map<string, number>();
      u.set(from, (u.get(from) ?? 0) + confidence);
      users.set(toId, u);
    }
  };
  for (const r of store.listRefs()) if (r.kind !== "import") use(r.provenance.file, r.toId, r.provenance.source, r.provenance.confidence, true);
  for (const e of store.listEdges()) {
    if (e.kind === "imports") use(e.provenance.file, e.toId, e.provenance.source, e.provenance.confidence, false);
    else if (USE_EDGES.has(e.kind) && !hasRefs(e.provenance.file)) use(e.provenance.file, e.toId, e.provenance.source, e.provenance.confidence, true);
  }
  const out = new Map<string, Map<string, number>>();
  const add = (a: string, b: string, w: number) => {
    const m = out.get(a) ?? new Map<string, number>();
    m.set(b, (m.get(b) ?? 0) + w);
    out.set(a, m);
  };
  for (const [key, { n, conf }] of pairs) {
    const [a, b] = key.split("\0") as [string, string];
    const w = Math.sqrt(n) * (conf / n);
    // both ways: a file is relevant to the files it uses and to the files that use it
    add(a, b, w);
    add(b, a, w);
  }

  // personalization: the focus targets, else the changed files, else uniform
  const focus = focusText === undefined ? [] : focusText.split(",").map((t) => t.trim()).filter((t) => t !== "");
  const focusFiles = new Set<string>();
  const focusSymbols = new Set<string>();
  for (const t of focus) {
    if (t.includes(":")) {
      const s = resolveTarget(store, ctx.workspace, t).symbol;
      focusFiles.add(s.file);
      if (s.kind !== "module") focusSymbols.add(s.id);
    } else {
      const f = normalizeFile(t, ctx.workspace);
      if (!isNode.has(f)) throw new TargetError(`"${f}" is not an indexed source file`);
      focusFiles.add(f);
    }
  }
  const changed = focusFiles.size > 0 ? [] : changedFiles(ctx).filter((f) => isNode.has(f));
  const seeds = focusFiles.size > 0 ? [...focusFiles] : changed;
  const personalization: MapData["personalization"] = focusFiles.size > 0 ? "focus" : changed.length > 0 ? "changed" : "none";
  const personal = new Map((seeds.length > 0 ? seeds : nodes).map((f, _, all) => [f, 1 / all.length]));
  const rank = nodes.length === 0 ? new Map<string, number>() : pageRank(nodes, out, personal);
  const ranked = [...nodes].sort((a, b) => rounded(rank.get(b)!) - rounded(rank.get(a)!) || (a < b ? -1 : 1));

  // symbols of a file: focus symbols, then by rank-weighted uses from other files, exported ones, source order
  const ownSymbols = new Map<string, SymbolFact[]>();
  for (const s of symbols) if (s.kind !== "module") (ownSymbols.get(s.file) ?? ownSymbols.set(s.file, []).get(s.file)!).push(s);
  const symbolsOf = (file: string): MapSymbol[] =>
    (ownSymbols.get(file) ?? [])
      .map((s) => ({ s, score: [...(users.get(s.id) ?? new Map<string, number>()).entries()].reduce((sum, [f, c]) => sum + c * rank.get(f)!, 0) }))
      .filter(({ s, score }) => score > 0 || s.exported || focusSymbols.has(s.id))
      .sort(
        (a, b) =>
          Number(focusSymbols.has(b.s.id)) - Number(focusSymbols.has(a.s.id)) ||
          rounded(b.score) - rounded(a.score) ||
          Number(b.s.exported) - Number(a.s.exported) ||
          a.s.range.startLine - b.s.range.startLine ||
          (a.s.id < b.s.id ? -1 : 1),
      )
      .slice(0, SYMBOLS_PER_FILE)
      .map(({ s, score }) => ({ target: displayTarget(s.id), kind: s.kind, signature: s.signature, score: rounded(score) }));

  const evidence: EvidenceSource[] = [...sources.entries()].sort((a, b) => (a[0] < b[0] ? -1 : 1)).map(([source, confidence]) => ({ source, confidence }));
  const caveats = [
    `files ranked by PageRank over references between files in both directions (damping ${DAMPING}, ${ITERATIONS} iterations), personalized toward ${
      personalization === "focus" ? `the focus: ${[...focusFiles].join(", ")}` : personalization === "changed" ? `the ${changed.length} changed files of the working tree` : "every file equally (no focus and no working-tree changes)"
    }; relevance, not quality`,
  ];
  const packet: Packet<MapData> = {
    title: `repo map: ${nodes.length} files ranked`,
    sections: [],
    evidence,
    caveats,
    next: [],
    data: { focus, personalization, budget, files: [], omitted: 0 },
  };
  // room for the omission caveat is reserved while filling: its final text is never longer than this one
  const omission = (n: number) => `${n} lower-ranked files left out by the budget of ${budget} tokens; raise --budget or narrow with --focus`;
  packet.caveats.push(omission(ranked.length));
  const fits = () => Math.max(estimateTokens(renderText(packet, "cli")), estimateTokens(renderText(packet, "mcp"))) <= budget;
  const setNext = () => {
    const top = packet.data.files[0];
    const sym = top?.symbols[0];
    packet.next = [
      ...(sym ? [{ tool: "context", args: { target: sym.target } } as NextStep, { tool: "refs", args: { target: sym.target } } as NextStep] : []),
      ...(top ? [{ tool: "outline", args: { file: top.file } } as NextStep] : []),
    ];
  };
  for (const file of ranked) {
    const entry: MapFile = { file, rank: rounded(rank.get(file)!), symbols: [] };
    const section: Section = { title: `${file}  (rank ${entry.rank.toFixed(4)})`, lines: [] };
    packet.data.files.push(entry);
    packet.sections.push(section);
    setNext();
    if (!fits()) {
      packet.data.files.pop();
      packet.sections.pop();
      setNext();
      break;
    }
    for (const s of symbolsOf(file)) {
      section.lines.push(`${s.target}  [${s.kind}]${s.signature ? `  ${s.signature}` : ""}`);
      entry.symbols.push(s);
      setNext();
      if (!fits()) {
        section.lines.pop();
        entry.symbols.pop();
        setNext();
        break;
      }
    }
  }
  packet.data.omitted = ranked.length - packet.data.files.length;
  packet.caveats.pop();
  if (packet.data.omitted > 0) packet.caveats.push(omission(packet.data.omitted));
  return packet;
}
