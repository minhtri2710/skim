import { readFileSync } from "node:fs";
import { isTypeScriptFamily, languageOf } from "../lang/registry.ts";
import { REF_LANGUAGES } from "../lang/occurrences.ts";
import type { SyntaxLanguage } from "../lang/registry.ts";
import { LSP_CONFIDENCE, lspReferences } from "../lsp/backend.ts";
import { REF_KINDS, type RefFact, type RefKind, type SymbolFact } from "../model.ts";
import { symbolEvidence, type NavContext } from "../nav/context.ts";
import { STATIC_CAVEAT, type EvidenceSource, type Packet, type Section } from "../output/packet.ts";
import { displayTarget, resolveTarget, TargetError } from "../slice/target.ts";

export const REF_FILTERS = [...REF_KINDS, "all"] as const;
export type RefFilter = (typeof REF_FILTERS)[number];

export interface RefHit {
  file: string;
  line: number;
  col: number;
  kind: RefKind;
  /** The symbol containing the reference. */
  from: string;
  /** The member it names when that is a base member the target overrides (a call through an interface). */
  via: string | null;
  source: string;
  confidence: number;
  text: string;
}

interface RefsData {
  target: string;
  kind: RefFilter;
  /** Count per kind before the filter. */
  counts: Record<RefKind, number>;
  refs: RefHit[];
}

/** Caveat for languages whose references are only resolved calls. */
const CALLS_ONLY =
  "references in this language are resolved calls only: reads, writes and type names are indexed for TS/JS, Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart and C/C++";

const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

/** 0-based position of a symbol's name in its declaration, for a language server. */
function namePosition(text: string, symbol: SymbolFact): { line: number; character: number } | null {
  const lines = text.split(/\r?\n/);
  const word = new RegExp(`\\b${symbol.name.replace(/[$()*+.?[\\\]^{|}]/g, "\\$&")}\\b`);
  for (let l = symbol.range.startLine - 1; l < Math.min(lines.length, symbol.range.endLine); l++) {
    const from = l === symbol.range.startLine - 1 ? symbol.range.startCol - 1 : 0;
    const m = word.exec(lines[l]!.slice(from));
    if (m) return { line: l, character: from + m.index };
  }
  return null;
}

/**
 * Every indexed reference to a symbol (calls, reads, writes, type names, import and export clauses), plus calls
 * through the interface or base members it implements; with lsp.enabled, the language server's references are
 * added for Python, Go, Java, Rust and C#.
 */
export async function refs(ctx: NavContext, targetText: string, kind: RefFilter): Promise<Packet<RefsData>> {
  const { symbol } = resolveTarget(ctx.store, ctx.workspace, targetText);
  if (symbol.kind === "module") throw new TargetError(`"${targetText}" names a file; use skim deps <file> for the files that import it`);
  const target = displayTarget(symbol.id);
  const own = ctx.store.refsTo(symbol.id).map((r) => ({ r, via: null as string | null }));
  const inherited = ctx.graph.basesOf(symbol.id).flatMap((base) => ctx.store.refsTo(base).filter((r) => r.kind === "call").map((r) => ({ r, via: displayTarget(base) })));
  const texts = new Map<string, string[]>();
  const lineText = (file: string, line: number) => {
    let lines = texts.get(file);
    if (!lines) {
      try {
        lines = readFileSync(ctx.workspace.absPath(file), "utf8").split(/\r?\n/);
      } catch {
        lines = [];
      }
      texts.set(file, lines);
    }
    return (lines[line - 1] ?? "").trim().slice(0, 160);
  };
  const hit = ({ r, via }: { r: RefFact; via: string | null }): RefHit => ({
    file: r.provenance.file,
    line: r.range.startLine,
    col: r.range.startCol,
    kind: r.kind,
    from: displayTarget(r.fromId),
    via,
    source: r.provenance.source,
    confidence: via === null ? r.provenance.confidence : Math.min(r.provenance.confidence, 0.7),
    text: lineText(r.provenance.file, r.range.startLine),
  });
  const hits = new Map<string, RefHit>();
  for (const x of [...own, ...inherited]) {
    const h = hit(x);
    const key = `${h.file}:${h.line}:${h.col}`;
    if (!hits.has(key)) hits.set(key, h);
  }

  const caveats = [STATIC_CAVEAT];
  const lang = languageOf(symbol.file);
  if (!isTypeScriptFamily(lang) && !REF_LANGUAGES.has(lang as SyntaxLanguage)) caveats.push(CALLS_ONLY);
  const lsp = ctx.workspace.config.lsp;
  if (lsp.enabled && lang !== null && !isTypeScriptFamily(lang)) {
    const wp = ctx.workspace.projectOf(symbol.file);
    const text = readFileSync(ctx.workspace.absPath(symbol.file), "utf8");
    const at = namePosition(text, symbol);
    if (wp && at) {
      const answer = await lspReferences(lsp, lang, { root: wp.root, absPath: (f) => ctx.workspace.absPath(f), fromAbsolute: (p) => ctx.workspace.fromAbsolute(p) }, symbol.file, at.line, at.character);
      caveats.push(...answer.caveats);
      for (const loc of answer.locations) {
        const key = `${loc.file}:${loc.line + 1}:${loc.character + 1}`;
        const existing = hits.get(key);
        if (existing) {
          hits.set(key, { ...existing, source: "lsp", confidence: Math.max(existing.confidence, LSP_CONFIDENCE) });
          continue;
        }
        const from = ctx.store.listSymbols(loc.file).filter((s) => s.range.startLine <= loc.line + 1 && loc.line + 1 <= s.range.endLine).at(-1);
        const after = lineText(loc.file, loc.line + 1);
        const raw = (texts.get(loc.file) ?? [])[loc.line] ?? "";
        const rest = raw.slice(loc.character + symbol.name.length).trimStart();
        hits.set(key, {
          file: loc.file,
          line: loc.line + 1,
          col: loc.character + 1,
          kind: rest.startsWith("(") ? "call" : "read",
          from: from ? displayTarget(from.id) : loc.file,
          via: null,
          source: "lsp",
          confidence: LSP_CONFIDENCE,
          text: after,
        });
      }
    }
  }

  const all = [...hits.values()].sort((a, b) => cmp(a.file, b.file) || a.line - b.line || a.col - b.col);
  const counts = Object.fromEntries(REF_KINDS.map((k) => [k, all.filter((h) => h.kind === k).length])) as Record<RefKind, number>;
  const shown = kind === "all" ? all : all.filter((h) => h.kind === kind);
  const byFile = new Map<string, RefHit[]>();
  for (const h of shown) byFile.set(h.file, [...(byFile.get(h.file) ?? []), h]);
  const sections: Section[] = [...byFile].map(([file, list]) => ({
    title: `${file} (${list.length})`,
    lines: list.map((h) => `${String(h.line).padStart(4)}:${h.col} [${h.kind}${h.via ? ` via ${h.via}` : ""}] in ${h.from}: ${h.text}`),
  }));
  const summary = REF_KINDS.filter((k) => counts[k] > 0).map((k) => `${counts[k]} ${k}`).join(", ");
  const evidence: EvidenceSource[] = [symbolEvidence(symbol.file)];
  for (const key of new Set(shown.map((h) => `${h.source}|${h.confidence}`))) {
    const [source, confidence] = key.split("|");
    evidence.push({ source: source as EvidenceSource["source"], confidence: Number(confidence) });
  }
  return {
    title: `references to ${target}${kind === "all" ? "" : ` (${kind})`}: ${shown.length}${summary ? ` of ${summary}` : ""}`,
    sections: sections.length > 0 ? sections : [{ title: "References", lines: [`no ${kind === "all" ? "" : `${kind} `}references in the project`] }],
    evidence,
    caveats,
    next: [
      { tool: "context", args: { target } },
      { tool: "callers", args: { target, depth: 2 } },
    ],
    data: { target, kind, counts, refs: shown },
  };
}
