import { isMap, isScalar, isSeq, LineCounter, parseAllDocuments, type Node as YamlNode } from "yaml";

export interface Heading {
  level: number;
  text: string;
  /** 1-based line of the heading. */
  line: number;
  /** Last line of the section: up to the next heading of the same or a higher level. */
  endLine: number;
}

export function isMarkdown(file: string): boolean {
  return /\.(md|markdown|mdx)$/i.test(file);
}

export function isKeyed(file: string): boolean {
  return /\.(ya?ml|json)$/i.test(file);
}

/** ATX and setext headings outside fenced code blocks and front matter. */
export function markdownHeadings(lines: readonly string[]): Heading[] {
  const found: Omit<Heading, "endLine">[] = [];
  let i = 0;
  if (lines[0]?.trim() === "---") {
    const end = lines.findIndex((l, j) => j > 0 && /^(---|\.\.\.)\s*$/.test(l));
    if (end > 0) i = end + 1;
  }
  let fence: { char: string; len: number } | null = null;
  for (; i < lines.length; i++) {
    const line = lines[i]!;
    const f = /^\s{0,3}(`{3,}|~{3,})/.exec(line);
    if (fence) {
      if (f && f[1]![0] === fence.char && f[1]!.length >= fence.len && line.trim() === f[1]) fence = null;
      continue;
    }
    if (f) {
      fence = { char: f[1]![0]!, len: f[1]!.length };
      continue;
    }
    const atx = /^\s{0,3}(#{1,6})(?:\s+(.*?))?\s*$/.exec(line);
    if (atx) {
      found.push({ level: atx[1]!.length, text: (atx[2] ?? "").replace(/\s+#+$/, "").trim(), line: i + 1 });
      continue;
    }
    const prev = lines[i - 1];
    if (/^\s{0,3}(=+|-+)\s*$/.test(line) && prev !== undefined && prev.trim() !== "" && found[found.length - 1]?.line !== i && !/^\s{0,3}(#|>|[-*+]\s|\d+\.\s)/.test(prev)) {
      found.push({ level: line.includes("=") ? 1 : 2, text: prev.trim(), line: i });
    }
  }
  return found.map((h, k) => {
    const next = found.slice(k + 1).find((o) => o.level <= h.level);
    let endLine = next ? next.line - 1 : lines.length;
    while (endLine > h.line && lines[endLine - 1]!.trim() === "") endLine--;
    return { ...h, endLine };
  });
}

/** GitHub-style anchor of a heading: lowercase, punctuation dropped, spaces to dashes. */
export function headingSlug(text: string): string {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s_-]/gu, "")
    .trim()
    .replace(/\s+/g, "-");
}

export interface KeyEntry {
  /** Dotted key path; prefixed with "[n]" when the file holds several YAML documents. */
  path: string;
  depth: number;
  line: number;
  endLine: number;
  /** Scalar value, "{n keys}" or "[n items]". */
  summary: string;
}

const MAX_VALUE = 60;

function summary(node: YamlNode | null | undefined): string {
  if (isMap(node)) return `{${node.items.length} key${node.items.length === 1 ? "" : "s"}}`;
  if (isSeq(node)) return `[${node.items.length} item${node.items.length === 1 ? "" : "s"}]`;
  if (isScalar(node)) {
    const v = String(node.value);
    return v.length > MAX_VALUE ? `${v.slice(0, MAX_VALUE)}...` : v;
  }
  return "";
}

/** Keys of a YAML or JSON file to maxDepth levels with their line ranges; null when the file does not parse. */
export function keyOutline(text: string, maxDepth = 2): KeyEntry[] | null {
  const lineCounter = new LineCounter();
  const docs = parseAllDocuments(text, { lineCounter });
  if (!Array.isArray(docs) || docs.some((d) => d.errors.length > 0)) return null;
  const lineOf = (offset: number) => lineCounter.linePos(offset).line;
  const out: KeyEntry[] = [];
  const walk = (node: YamlNode | null | undefined, prefix: string, depth: number): void => {
    if (!isMap(node) || depth >= maxDepth) return;
    for (const pair of node.items) {
      const key = isScalar(pair.key) ? String(pair.key.value) : String(pair.key);
      const keyRange = (pair.key as YamlNode | null)?.range;
      const value = pair.value as YamlNode | null;
      if (!keyRange) continue;
      const end = value?.range ? value.range[1] : keyRange[1];
      const path = prefix === "" ? key : `${prefix}.${key}`;
      let endLine = lineOf(Math.max(keyRange[0], end - 1));
      out.push({ path, depth, line: lineOf(keyRange[0]), endLine, summary: summary(value) });
      walk(value, path, depth + 1);
      endLine = 0;
    }
  };
  docs.forEach((d, i) => walk(d.contents as YamlNode | null, docs.length > 1 ? `[${i}]` : "", 0));
  return out;
}
