import type { NextStep, Packet, Section } from "../output/packet.ts";
import { searchSymbols, symbolHit, type SymbolHit } from "../slice/query.ts";
import { editDistance, lineTarget, TargetError } from "../slice/target.ts";
import { symbolEvidence, type NavContext } from "./context.ts";
import { inScope, readText, splitLines, workspaceFiles } from "./files.ts";
import { regionsOf, type RegionKind } from "./regions.ts";

export type DiscoverIn = "code" | "comments" | "strings" | "all";

export const DISCOVER_LIMITS = { symbols: 20, files: 20, text: 100, perFile: 10 } as const;
const MAX_LINE = 200;

interface TextHit {
  target: string;
  file: string;
  line: number;
  /** Where the first match on the line is: code, comment, string, or text (files without a known language). */
  region: RegionKind;
  text: string;
}

export interface DiscoverData {
  query: string;
  in: DiscoverIn;
  regex: boolean;
  scope: string;
  symbols: SymbolHit[];
  files: string[];
  text: TextHit[];
  /** True when a section hit its cap. */
  truncated: boolean;
}

const WANT: Record<DiscoverIn, (r: RegionKind) => boolean> = {
  all: () => true,
  code: (r) => r === "code",
  comments: (r) => r === "comment",
  strings: (r) => r === "string",
};

function matcher(query: string, regex: boolean): RegExp {
  // smart case: case-sensitive only when the query has an uppercase letter
  const flags = /[A-Z]/.test(query) ? "g" : "gi";
  if (!regex) return new RegExp(query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), flags);
  try {
    return new RegExp(query, flags);
  } catch (err) {
    throw new TargetError(`invalid --regex pattern: ${(err as Error).message}`);
  }
}

function clip(text: string): string {
  const t = text.trim();
  return t.length > MAX_LINE ? `${t.slice(0, MAX_LINE)}...` : t;
}

/**
 * Finds a name or text: symbols whose name matches first, then files whose path contains the query,
 * then matching lines of workspace files, each classified as code, comment or string.
 */
export async function discover(ctx: NavContext, query: string, opts: { in: DiscoverIn; regex: boolean; scope: string }): Promise<Packet<DiscoverData>> {
  if (query === "") throw new TargetError("discover needs a non-empty query");
  const re = matcher(query, opts.regex);
  const files = workspaceFiles(ctx.workspace).filter((f) => inScope(f, opts.scope));
  let truncated = false;
  const nameSearch = opts.in === "all" || opts.in === "code";

  const symbols = nameSearch
    ? (opts.regex
        ? ctx.store
            .listSymbols()
            .filter((s) => s.kind !== "module" && inScope(s.file, opts.scope) && ((re.lastIndex = 0), re.test(s.name)))
            .map(symbolHit)
        : searchSymbols(ctx.store, query, Number.MAX_SAFE_INTEGER).filter((h) => inScope(h.target.slice(0, h.target.lastIndexOf(":")), opts.scope)))
    : [];
  if (symbols.length > DISCOVER_LIMITS.symbols) truncated = true;
  const shownSymbols = symbols.slice(0, DISCOVER_LIMITS.symbols);

  const pathHits = nameSearch ? files.filter((f) => ((re.lastIndex = 0), re.test(f))) : [];
  if (pathHits.length > DISCOVER_LIMITS.files) truncated = true;

  const text: TextHit[] = [];
  const want = WANT[opts.in];
  for (const file of files) {
    if (text.length >= DISCOVER_LIMITS.text) {
      truncated = true;
      break;
    }
    const content = readText(ctx.workspace, file);
    if (content === null) continue;
    re.lastIndex = 0;
    if (!re.test(content)) continue;
    const regions = await regionsOf(file, content);
    const lines = splitLines(content);
    let offset = 0;
    let inFile = 0;
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i]!;
      re.lastIndex = 0;
      for (let m = re.exec(line); m !== null; m = re.exec(line)) {
        const region = regions.kindAt(offset + m.index);
        if (want(region)) {
          if (inFile === DISCOVER_LIMITS.perFile || text.length === DISCOVER_LIMITS.text) {
            truncated = true;
          } else {
            text.push({ target: lineTarget(file, i + 1), file, line: i + 1, region, text: clip(line) });
            inFile++;
          }
          break;
        }
        if (m[0] === "") re.lastIndex++;
      }
      // splitLines drops "\r": the offset follows the original line ending
      offset += line.length + (content[offset + line.length] === "\r" ? 2 : 1);
    }
  }

  const sections: Section[] = [];
  if (shownSymbols.length > 0) sections.push({ title: `Symbols (${symbols.length})`, priority: 2, lines: shownSymbols.map((h) => `${h.target}  [${h.kind}${h.exported ? ", exported" : ""}] lines ${h.lines}`) });
  if (pathHits.length > 0) sections.push({ title: `Files (${pathHits.length})`, priority: 1, lines: pathHits.slice(0, DISCOVER_LIMITS.files) });
  if (text.length > 0) sections.push({ title: `Text (${text.length}${truncated ? "+" : ""})`, lines: text.map((h) => `${h.target} [${h.region}] ${h.text}`) });
  const next: NextStep[] = [];
  const caveats: string[] = [];
  if (truncated) caveats.push(`results capped (${DISCOVER_LIMITS.symbols} symbols, ${DISCOVER_LIMITS.files} files, ${DISCOVER_LIMITS.text} lines, ${DISCOVER_LIMITS.perFile} per file): narrow with --scope or --in`);
  if (shownSymbols[0]) next.push({ tool: "context", args: { target: shownSymbols[0].target } });
  if (pathHits[0]) next.push({ tool: "outline", args: { file: pathHits[0] } });
  const firstPerFile = text.filter((h, i) => text.findIndex((o) => o.file === h.file) === i);
  for (const h of firstPerFile.slice(0, 3)) next.push({ tool: "show", args: { targets: lineTarget(h.file, Math.max(1, h.line - 5), h.line + 5) } });
  if (sections.length === 0) sections.push({ title: "No matches", lines: tryHints(ctx, query, opts) });
  return {
    title: `discover "${query}"${opts.in === "all" ? "" : ` in ${opts.in}`}${opts.scope ? ` under ${opts.scope}` : ""}`,
    sections,
    evidence: shownSymbols.map((h) => symbolEvidence(ctx, h.target.slice(0, h.target.lastIndexOf(":")))),
    caveats,
    next,
    data: { query, in: opts.in, regex: opts.regex, scope: opts.scope, symbols: shownSymbols, files: pathHits.slice(0, DISCOVER_LIMITS.files), text, truncated },
  };
}

/** Recovery hints for zero matches: widen the search, or the nearest symbol names. */
function tryHints(ctx: NavContext, query: string, opts: { in: DiscoverIn; regex: boolean; scope: string }): string[] {
  const hints: string[] = [];
  const flags = [opts.regex && "--regex", opts.in !== "all" && `--in ${opts.in}`, opts.scope && `--scope ${opts.scope}`].filter(Boolean).join(" ");
  if (opts.scope) hints.push(`skim discover '${query}'${opts.in !== "all" ? ` --in ${opts.in}` : ""}   (without --scope)`);
  if (opts.in !== "all") hints.push(`skim discover '${query}'${opts.scope ? ` --scope ${opts.scope}` : ""}   (--in all)`);
  const words = query.split(/[\s_.:/-]+|(?<=[a-z])(?=[A-Z])/).filter((w) => w.length >= 3);
  if (!opts.regex && words.length > 1) hints.push(`skim discover '${words.sort((a, b) => b.length - a.length)[0]}'   (one word of the query)`);
  const names = [...new Set(ctx.store.listSymbols().filter((s) => s.kind !== "module").map((s) => s.name))];
  const near = names
    .map((n) => ({ n, d: editDistance(query, n) }))
    .filter((x) => x.d <= Math.max(2, Math.floor(query.length / 3)))
    .sort((a, b) => a.d - b.d || (a.n < b.n ? -1 : 1))
    .slice(0, 3);
  for (const { n } of near) hints.push(`skim discover ${n}   (similar symbol name)`);
  if (!opts.regex && query.length >= 6) hints.push(`skim discover '${query.slice(0, Math.ceil(query.length / 2))}'   (a prefix of the query)`);
  hints.push("skim overview   (languages, directories and entry points of the workspace)");
  return [`no symbol, path or text matches ${opts.regex ? `/${query}/` : `"${query}"`}${flags ? ` with ${flags}` : ""}`, "Try:", ...hints.map((h) => `  ${h}`)];
}
