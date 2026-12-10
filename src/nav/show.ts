import type { EvidenceSource, NextStep, Packet, Section } from "../output/packet.ts";
import { displayTarget, lineTarget, normalizeFile, resolveTarget, TargetError } from "../slice/target.ts";
import { symbolEvidence, type NavContext } from "./context.ts";
import { headingSlug, isKeyed, isMarkdown, keyOutline, markdownHeadings } from "./doc.ts";
import { numbered, splitLines } from "./files.ts";
import { workspaceText } from "./outline.ts";

/** Lines shown for a whole-file target; longer files continue through a line-range Next step. */
export const SHOW_FILE_LINES = 200;

interface ShowTarget {
  file: string;
  /** Line ranges, a symbol / heading / key name, or nothing for the whole file. */
  ranges?: { start: number; end: number }[];
  name?: string;
}

interface ShownPart {
  target: string;
  file: string;
  start: number;
  end: number;
  /** What the range is: lines, symbol <kind>, heading, key. */
  kind: string;
}

const RANGE = /^(\d+)(?:-(\d+))?$/;

/** Splits on commas outside <...>, so generic selectors such as Map<K, V> stay one piece. */
function splitTopLevel(text: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let cur = "";
  for (const ch of text) {
    if (ch === "<") depth++;
    else if (ch === ">" && depth > 0) depth--;
    if (ch === "," && depth === 0) {
      out.push(cur.trim());
      cur = "";
    } else cur += ch;
  }
  out.push(cur.trim());
  return out.filter((s) => s !== "");
}

function parseRange(text: string, whole: string): { start: number; end: number } {
  const m = RANGE.exec(text)!;
  const start = Number(m[1]);
  const end = m[2] === undefined ? start : Number(m[2]);
  if (start < 1 || end < start) throw new TargetError(`invalid line range "${text}" in "${whole}"`);
  return { start, end };
}

/**
 * "<file>", "<file>:<a-b>[,<c-d>...]", "<file>:<symbol>", "<file.md>:<Heading>", "<file.yaml>:<key.path>",
 * several separated by commas. A bare range after a comma belongs to the file before it.
 */
export function parseShowTargets(text: string, ctx: NavContext): ShowTarget[] {
  const out: ShowTarget[] = [];
  for (const piece of splitTopLevel(text)) {
    const prev = out[out.length - 1];
    if (RANGE.test(piece)) {
      if (!prev?.ranges) throw new TargetError(`line range "${piece}" has no file: write <file>:${piece}`);
      prev.ranges.push(parseRange(piece, text));
      continue;
    }
    const colon = piece.indexOf(":", piece.lastIndexOf("/") + 1);
    if (colon <= 0) {
      out.push({ file: normalizeFile(piece, ctx.workspace) });
      continue;
    }
    const file = normalizeFile(piece.slice(0, colon), ctx.workspace);
    const rest = piece.slice(colon + 1);
    if (rest === "") out.push({ file });
    else if (RANGE.test(rest)) out.push({ file, ranges: [parseRange(rest, text)] });
    else out.push({ file, name: rest });
  }
  if (out.length === 0) throw new TargetError("no target given");
  return out;
}

export interface ShowData {
  parts: ShownPart[];
}

/** Reads files, line ranges, symbols, markdown sections and YAML/JSON keys as numbered lines. */
export function show(ctx: NavContext, text: string): Packet<ShowData> {
  const sections: Section[] = [];
  const parts: ShownPart[] = [];
  const evidence: EvidenceSource[] = [];
  const caveats: string[] = [];
  const next: NextStep[] = [];
  const add = (p: ShownPart, lines: readonly string[]) => {
    const end = Math.min(p.end, lines.length);
    if (p.start > lines.length) throw new TargetError(`${lineTarget(p.file, p.start, p.end)} is past the end of ${p.file} (${lines.length} lines)`);
    const part = { ...p, end };
    parts.push(part);
    sections.push({ title: `${part.target} [${part.kind}] lines ${part.start}-${end}`, lines: numbered(lines, part.start, end) });
  };
  for (const t of parseShowTargets(text, ctx)) {
    const lines = splitLines(workspaceText(ctx, t.file));
    if (t.ranges) {
      for (const r of t.ranges) add({ target: lineTarget(t.file, r.start, r.end), file: t.file, ...r, kind: "lines" }, lines);
      next.push({ tool: "outline", args: { file: t.file } });
    } else if (t.name === undefined) {
      const end = Math.min(lines.length, SHOW_FILE_LINES);
      add({ target: t.file, file: t.file, start: 1, end, kind: "file" }, lines);
      if (lines.length > end) {
        caveats.push(`${t.file}: first ${end} of ${lines.length} lines`);
        next.push({ tool: "show", args: { targets: lineTarget(t.file, end + 1, Math.min(lines.length, end + SHOW_FILE_LINES)) } });
      }
      next.push({ tool: "outline", args: { file: t.file } });
    } else if (isMarkdown(t.file)) {
      const want = t.name.toLowerCase();
      const all = markdownHeadings(lines);
      const hits = all.filter((h) => h.text.toLowerCase() === want);
      const found = hits.length > 0 ? hits : all.filter((h) => headingSlug(h.text) === headingSlug(t.name!));
      if (found.length === 0) {
        throw new TargetError(`no heading "${t.name}" in ${t.file}${all.length > 0 ? `; headings: ${all.slice(0, 8).map((h) => h.text).join(", ")}` : ""}`);
      }
      for (const h of found) add({ target: `${t.file}:${h.text}`, file: t.file, start: h.line, end: h.endLine, kind: "heading" }, lines);
    } else if (isKeyed(t.file) && ctx.store.listSymbols(t.file).length === 0) {
      const keys = keyOutline(lines.join("\n"), Number.POSITIVE_INFINITY) ?? [];
      const hit = keys.find((k) => k.path === t.name);
      if (!hit) throw new TargetError(`no key "${t.name}" in ${t.file}${keys.length > 0 ? `; keys: ${keys.filter((k) => k.depth === 0).slice(0, 8).map((k) => k.path).join(", ")}` : ""}`);
      add({ target: `${t.file}:${hit.path}`, file: t.file, start: hit.line, end: hit.endLine, kind: "key" }, lines);
    } else {
      const { symbol } = resolveTarget(ctx.store, ctx.workspace, `${t.file}:${t.name}`);
      const target = displayTarget(symbol.id);
      add({ target, file: t.file, start: symbol.range.startLine, end: symbol.range.endLine, kind: `symbol ${symbol.kind}` }, lines);
      evidence.push(symbolEvidence(ctx, t.file));
      next.push({ tool: "context", args: { target } });
    }
  }
  return {
    title: `show ${parts.map((p) => p.target).join(", ")}`,
    sections,
    evidence,
    caveats,
    next,
    data: { parts },
  };
}
