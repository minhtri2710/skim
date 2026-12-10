import { isAbsolute, relative, sep } from "node:path";
import { symbolId, type SymbolFact } from "../model.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";

/**
 * The one user-facing target syntax: "<relpath>:<qualifiedName>", "<relpath>:<line>" or
 * "<relpath>:<start>-<end>". Internal ids are "<relpath>#<qualifiedName>"; every output prints
 * targets through displayTarget so they can be pasted back verbatim.
 */
interface ParsedTarget {
  file: string;
  name?: string;
  lines?: { start: number; end: number };
}

interface ResolvedTarget {
  symbol: SymbolFact;
  /** Present when the target named lines rather than a symbol. */
  lines: { start: number; end: number } | null;
}

export class TargetError extends Error {}

const TARGET_HINT = "expected <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>";

export function displayTarget(id: string): string {
  if (id.startsWith("ext:") || id.startsWith("unresolved:")) return id;
  const i = id.indexOf("#");
  return i < 0 ? id : `${id.slice(0, i)}:${id.slice(i + 1)}`;
}

export function lineTarget(file: string, start: number, end = start): string {
  return end === start ? `${file}:${start}` : `${file}:${start}-${end}`;
}

/** Logical path of a file argument: absolute paths map through the workspace projects; relative ones are logical already. */
export function normalizeFile(file: string, ws: Workspace): string {
  const rel = isAbsolute(file) ? (ws.fromAbsolute(file) ?? relative(ws.root, file)) : file;
  return rel.split(sep).join("/").replace(/^(\.\/)+/, "");
}

export function parseTarget(text: string, ws: Workspace): ParsedTarget {
  const i = text.lastIndexOf(":");
  if (i <= 0 || i === text.length - 1) throw new TargetError(`invalid target "${text}": ${TARGET_HINT}`);
  const file = normalizeFile(text.slice(0, i), ws);
  const rest = text.slice(i + 1);
  const lines = /^(\d+)(?:-(\d+))?$/.exec(rest);
  if (!lines) return { file, name: rest };
  const start = Number(lines[1]);
  const end = lines[2] === undefined ? start : Number(lines[2]);
  if (start < 1 || end < start) throw new TargetError(`invalid line range in "${text}"`);
  return { file, lines: { start, end } };
}

/** Case-insensitive Levenshtein distance. */
export function editDistance(a: string, b: string): number {
  const x = a.toLowerCase();
  const y = b.toLowerCase();
  let prev = Array.from({ length: y.length + 1 }, (_, j) => j);
  for (let i = 1; i <= x.length; i++) {
    const cur = [i];
    for (let j = 1; j <= y.length; j++) {
      cur.push(Math.min(prev[j]! + 1, cur[j - 1]! + 1, prev[j - 1]! + (x[i - 1] === y[j - 1] ? 0 : 1)));
    }
    prev = cur;
  }
  return prev[y.length]!;
}

function span(s: SymbolFact): number {
  return s.range.endLine - s.range.startLine;
}

export function resolveTarget(store: Store, ws: Workspace, text: string): ResolvedTarget {
  const parsed = parseTarget(text, ws);
  const symbols = store.listSymbols(parsed.file);
  if (symbols.length === 0) throw new TargetError(`"${parsed.file}" is not an indexed source file`);
  if (parsed.lines) {
    const { start, end } = parsed.lines;
    let best: SymbolFact | undefined;
    for (const s of symbols) {
      if (s.range.startLine > start || s.range.endLine < end) continue;
      if (!best || span(s) <= span(best)) best = s;
    }
    if (!best) {
      const last = symbols[0]!.range.endLine;
      throw new TargetError(`lines ${start}-${end} are outside ${parsed.file} (${last} lines)`);
    }
    return { symbol: best, lines: parsed.lines };
  }
  const symbol = store.getSymbol(symbolId(parsed.file, parsed.name!));
  if (symbol) return { symbol, lines: null };
  const name = parsed.name!;
  const qualified = (s: SymbolFact) => s.id.slice(s.id.indexOf("#") + 1);
  const ranked = symbols
    .filter((s) => s.kind !== "module")
    .map((s) => ({ s, d: Math.min(editDistance(name, qualified(s)), editDistance(name, s.name)) }))
    .sort((a, b) => a.d - b.d || (a.s.id < b.s.id ? -1 : a.s.id > b.s.id ? 1 : 0));
  const list = ranked.slice(0, 5).map(({ s }) => displayTarget(s.id));
  throw new TargetError(`no symbol "${name}" in ${parsed.file}${list.length > 0 ? `; candidates: ${list.join(", ")}` : ""}`);
}
