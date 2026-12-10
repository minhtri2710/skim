import { readFileSync, statSync } from "node:fs";
import { discoverFiles, type Workspace } from "../workspace/workspace.ts";

/** Larger files are not read as text (generated bundles, data dumps). */
const MAX_TEXT_BYTES = 1_000_000;

/** Every discovered file of every project as sorted logical paths (all file types, not only indexed languages). */
export function workspaceFiles(ws: Workspace): string[] {
  return ws.projects.flatMap((p) => discoverFiles(ws, p).map((f) => p.prefix + f)).sort();
}

/** UTF-8 text of a workspace file, or null when it is missing, binary (contains NUL) or too large. */
export function readText(ws: Workspace, file: string): string | null {
  let buf: Buffer;
  try {
    const abs = ws.absPath(file);
    const st = statSync(abs);
    if (!st.isFile() || st.size > MAX_TEXT_BYTES) return null;
    buf = readFileSync(abs);
  } catch {
    return null;
  }
  return buf.includes(0) ? null : buf.toString("utf8");
}

/** Lines of a text without the empty string after a final newline. */
export function splitLines(text: string): string[] {
  const lines = text.split(/\r?\n/);
  if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
  return lines;
}

/** Lines start..end (1-based, inclusive) prefixed with right-aligned line numbers. */
export function numbered(lines: readonly string[], start: number, end: number): string[] {
  const width = String(end).length;
  const out: string[] = [];
  for (let n = start; n <= end; n++) out.push(`${String(n).padStart(width)}| ${lines[n - 1] ?? ""}`);
  return out;
}

/** True when the logical path is the scope directory/file itself or lies under it; an empty scope matches everything. */
export function inScope(file: string, scope: string): boolean {
  const s = scope.replace(/^(\.\/)+/, "").replace(/\/+$/, "");
  return s === "" || s === "." || file === s || file.startsWith(`${s}/`);
}
