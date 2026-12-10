import { confidenceOf, renderStep, type Packet } from "./packet.ts";

const MARKDOWN_SPECIAL = /[\\`*_[\]<>#|~]/g;

/** Escapes text so GitHub renders it literally (no emphasis, links, HTML or tables). */
export function escapeMarkdown(text: string): string {
  return text.replace(MARKDOWN_SPECIAL, (c) => `\\${c}`);
}

const NUMBERED = /^\s*\d+\| /;

/** A section line as a list item; indented lines and lines that are list items themselves nest one level. */
function listItem(line: string): string {
  const m = /^(\s*)(?:- )?(.*)$/.exec(line)!;
  const nested = m[1]!.length > 0 || line.trimStart().startsWith("- ");
  return `${nested ? "  " : ""}- ${escapeMarkdown(m[2]!.trim())}`;
}

/**
 * Markdown rendering of a packet for PR comments and job summaries: the title as a heading, confidence and
 * caveats as a quote, sections as lists (numbered source lines as code blocks), and Next as commands.
 */
export function renderMarkdown(packet: Packet): string {
  const out = [`### ${escapeMarkdown(packet.title)}`, ""];
  const c = confidenceOf(packet.evidence);
  const notes = [...(c ? [`confidence: ${c.label} (${c.sources.join(", ")}; min ${c.min.toFixed(2)})`] : []), ...packet.caveats.map((x) => `caveat: ${x}`)];
  if (notes.length > 0) out.push(...notes.map((n) => `> ${escapeMarkdown(n)}  `), "");
  for (const s of packet.sections) {
    out.push(`#### ${escapeMarkdown(s.title)}`, "");
    if (s.lines.length > 0 && s.lines.every((l) => NUMBERED.test(l))) {
      const fence = "`".repeat(Math.max(3, ...s.lines.map((l) => (l.match(/`+/g) ?? []).reduce((m, x) => Math.max(m, x.length + 1), 0))));
      out.push(fence, ...s.lines, fence, "");
    } else {
      out.push(...s.lines.map(listItem), "");
    }
  }
  const next = [...new Set(packet.next.map((n) => renderStep(n, "cli")))];
  if (next.length > 0) out.push("Next:", "", ...next.map((n) => `- \`${n}\``), "");
  return out.join("\n");
}
