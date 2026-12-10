import type { EffectFact, SymbolFact } from "../model.ts";
import type { Packet } from "../output/packet.ts";
import { displayTarget, normalizeFile, TargetError } from "../slice/target.ts";
import { symbolEvidence, type NavContext } from "./context.ts";
import { isKeyed, isMarkdown, keyOutline, markdownHeadings } from "./doc.ts";
import { numbered, readText, splitLines, workspaceFiles } from "./files.ts";

/** Lines of a file without structure shown by outline. */
export const RAW_OUTLINE_LINES = 40;

export function effectText(e: EffectFact): string {
  return `${e.kind} ${e.operation} ${e.target}${e.idempotent ? " (idempotent)" : ""}`;
}

interface CodeEntry {
  target: string;
  kind: string;
  exported: boolean;
  lines: string;
  depth: number;
  signature: string;
  entryPoints: string[];
  effects: string[];
}

export type OutlineData =
  | { file: string; format: "code"; symbols: CodeEntry[] }
  | { file: string; format: "markdown"; headings: { target: string; level: number; text: string; lines: string }[] }
  | { file: string; format: "keys"; keys: { target: string; path: string; depth: number; lines: string; value: string }[] }
  | { file: string; format: "text"; lines: number; shown: number };

/** Text of a workspace file for read commands; throws a TargetError for files outside the workspace, binary or too large. */
export function workspaceText(ctx: NavContext, file: string): string {
  if (!workspaceFiles(ctx.workspace).includes(file)) {
    throw new TargetError(`"${file}" is not a file of the workspace (missing, ignored by git, or excluded in .skim-rules.yaml)`);
  }
  const text = readText(ctx.workspace, file);
  if (text === null) throw new TargetError(`"${file}" is binary or larger than 1 MB`);
  return text;
}

function codeOutline(ctx: NavContext, file: string, all: readonly SymbolFact[]): Packet<OutlineData> {
  const graph = ctx.graph;
  const stack: SymbolFact[] = [];
  const symbols: CodeEntry[] = [];
  for (const s of all) {
    if (s.kind === "module") continue;
    while (stack.length > 0 && stack[stack.length - 1]!.range.endLine < s.range.startLine) stack.pop();
    const depth = stack.length;
    stack.push(s);
    symbols.push({
      target: displayTarget(s.id),
      kind: s.kind,
      exported: s.exported,
      lines: `${s.range.startLine}-${s.range.endLine}`,
      depth,
      signature: s.signature,
      entryPoints: graph.entryPointsOf(s.id).map((e) => `${e.kind} ${e.detail}`),
      effects: graph.effectsOf(s.id).map(effectText),
    });
  }
  const lines = symbols.map((s) => {
    const marks = [...s.entryPoints.map((e) => `entry: ${e}`), ...s.effects.map((e) => `effect: ${e}`)];
    return `${"  ".repeat(s.depth)}${s.target}  [${s.kind}${s.exported ? ", exported" : ""}] lines ${s.lines}${s.signature ? `  ${s.signature}` : ""}${marks.length > 0 ? `  {${marks.join("; ")}}` : ""}`;
  });
  const firstFn = symbols.find((s) => s.kind !== "variable" && s.kind !== "class") ?? symbols[0];
  return {
    title: `outline of ${file}`,
    sections: [{ title: `Symbols (${symbols.length})`, lines: lines.length > 0 ? lines : ["no symbols besides top-level statements"] }],
    evidence: [symbolEvidence(ctx, file)],
    caveats: [],
    next: firstFn ? [{ tool: "context", args: { target: firstFn.target } }] : [{ tool: "context", args: { target: `${file}:1` } }],
    data: { file, format: "code", symbols },
  };
}

/**
 * Outline of any workspace file: symbols of indexed code, markdown headings, YAML/JSON keys to depth 2,
 * or the first lines of other text.
 */
export function outline(ctx: NavContext, fileText: string): Packet<OutlineData> {
  const file = normalizeFile(fileText, ctx.workspace);
  const symbols = ctx.store.listSymbols(file);
  if (symbols.length > 0) return codeOutline(ctx, file, symbols);
  const lines = splitLines(workspaceText(ctx, file));
  if (isMarkdown(file)) {
    const headings = markdownHeadings(lines).map((h) => ({ target: `${file}:${h.text}`, level: h.level, text: h.text, lines: `${h.line}-${h.endLine}` }));
    return {
      title: `outline of ${file}`,
      sections: [{ title: `Headings (${headings.length})`, lines: headings.length > 0 ? headings.map((h) => `${"  ".repeat(h.level - 1)}${"#".repeat(h.level)} ${h.text}  lines ${h.lines}`) : ["no headings"] }],
      evidence: [],
      caveats: [],
      next: headings[0] ? [{ tool: "show", args: { targets: headings[0].target } }] : [{ tool: "show", args: { targets: file } }],
      data: { file, format: "markdown", headings },
    };
  }
  if (isKeyed(file)) {
    const keys = keyOutline(lines.join("\n"));
    if (keys !== null) {
      const entries = keys.map((k) => ({ target: `${file}:${k.path}`, path: k.path, depth: k.depth, lines: `${k.line}-${k.endLine}`, value: k.summary }));
      return {
        title: `outline of ${file}`,
        sections: [{ title: `Keys (${entries.length})`, lines: entries.length > 0 ? entries.map((k) => `${"  ".repeat(k.depth)}${k.path}: ${k.value}  lines ${k.lines}`) : ["no keys"] }],
        evidence: [],
        caveats: [],
        next: entries[0] ? [{ tool: "show", args: { targets: entries[0].target } }] : [{ tool: "show", args: { targets: file } }],
        data: { file, format: "keys", keys: entries },
      };
    }
  }
  const shown = Math.min(lines.length, RAW_OUTLINE_LINES);
  return {
    title: `outline of ${file}`,
    sections: [{ title: `First ${shown} of ${lines.length} lines`, lines: numbered(lines, 1, shown) }],
    evidence: [],
    caveats: [isKeyed(file) ? "the file does not parse as YAML/JSON: raw lines shown" : "no structure known for this file type: raw lines shown"],
    next: lines.length > shown ? [{ tool: "show", args: { targets: `${file}:${shown + 1}-${Math.min(lines.length, shown + 200)}` } }] : [],
    data: { file, format: "text", lines: lines.length, shown },
  };
}
