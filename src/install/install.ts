import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { getPath, hasComments, isEmptyObject, JsonEditError, removePath, setPath } from "./jsonedit.ts";
import { location, markerDirs, TARGETS, type ConfigLocation, type Scope, type Target } from "./targets.ts";
import { hasTable, removeTable, setTable, TomlEditError } from "./toml.ts";

export const BACKUP_SUFFIX = ".skim-bak";
/** Instruction files that get a usage line when they already exist; skim never creates them. */
const DOC_FILES = ["AGENTS.md", "CLAUDE.md"];
const MARK_START = "<!-- skim -->";
const MARK_END = "<!-- /skim -->";
const DOC_LINE = "Code questions: use the skim MCP server (call skim_explore first) or the skim CLI (skim explore, skim guide).";

interface InstallOptions {
  root: string;
  /** Explicit targets; empty: the targets whose project or global directory exists, else claude-code. */
  targets: readonly Target[];
  global: boolean;
  /** The MCP server command line. */
  command: readonly string[];
}

interface Change {
  file: string;
  /** What skim's part of the file becomes. */
  action: "create" | "update" | "remove" | "delete" | "unchanged" | "refused";
  /** Targets configured in this file. */
  targets: Target[];
  /** Why the file is left untouched, with the snippet to insert by hand. */
  reason?: string;
  /** The full new file content (undefined when deleted, unchanged or refused). */
  text?: string;
  /** The skim entry written, for display. */
  entry?: string;
}

/** The MCP server command of the running skim: the compiled binary, or this runtime and the absolute cli.ts; then the absolute root. */
export function serverCommand(root: string): string[] {
  const program = Bun.isStandaloneExecutable ? [process.execPath] : [process.execPath, resolve(import.meta.dir, "..", "cli.ts")];
  return [...program, "mcp", "--root", resolve(root)];
}

function detectTargets(root: string): Target[] {
  const found = TARGETS.filter((t) => markerDirs(t, root).some((d) => existsSync(d)));
  return found.length > 0 ? found : ["claude-code"];
}

function tomlBody(entry: unknown): string {
  const e = entry as { command: string; args: string[] };
  return `command = ${JSON.stringify(e.command)}\nargs = [${e.args.map((a) => JSON.stringify(a)).join(", ")}]\n`;
}

function snippet(loc: ConfigLocation, entry: unknown): string {
  if (loc.format === "toml") return `[${loc.key[0]}]\n${tomlBody(entry)}`;
  let nested: unknown = entry;
  for (const k of [...loc.key].reverse()) nested = { [k]: nested };
  return JSON.stringify(nested, null, 2);
}

/** The new file text with skim's entry set (install) or removed (uninstall); null when unchanged. */
function editConfig(loc: ConfigLocation, text: string | null, install: boolean, command: readonly string[]): string | null {
  const entry = loc.entry(command);
  if (loc.format === "toml") {
    if (text === null) return install ? `[${loc.key[0]}]\n${tomlBody(entry)}` : null;
    return install ? setTable(text, loc.key[0]!, tomlBody(entry)) : hasTable(text, loc.key[0]!) ? removeTable(text, loc.key[0]!) : text;
  }
  if (text === null) return install ? `${snippet(loc, entry)}\n` : null;
  if (text.trim() === "") return install ? `${snippet(loc, entry)}\n` : text;
  if (hasComments(text)) throw new JsonEditError("the file has comments, which an edit would have to drop");
  if (install) return JSON.stringify(getPath(text, loc.key)) === JSON.stringify(entry) ? text : setPath(text, loc.key, entry);
  return removePath(text, loc.key);
}

function emptyConfig(loc: ConfigLocation, text: string): boolean {
  return loc.format === "toml" ? text.trim() === "" : isEmptyObject(text);
}

function editDoc(text: string, install: boolean): string {
  const start = text.indexOf(MARK_START);
  const end = text.indexOf(MARK_END, start);
  const block = `${MARK_START}\n${DOC_LINE}\n${MARK_END}\n`;
  if (start !== -1 && end !== -1) {
    let stop = end + MARK_END.length;
    if (text[stop] === "\n") stop++;
    if (install) return text.slice(0, start) + block + text.slice(stop);
    // install appended "\n" + block, so take the separating blank line back
    const from = start > 0 && text.slice(0, start).endsWith("\n\n") && stop === text.length ? start - 1 : start;
    return text.slice(0, from) + text.slice(stop);
  }
  if (!install) return text;
  return `${text}${text === "" || text.endsWith("\n") ? "" : "\n"}${text === "" ? "" : "\n"}${block}`;
}

/**
 * The changes install (or uninstall) makes, without writing anything. Files shared by several targets
 * (.mcp.json of claude-code and copilot) are edited once. Instruction files get the usage line only on
 * project installs and only when they exist.
 */
export function planChanges(opts: InstallOptions, install: boolean): Change[] {
  const scope: Scope = opts.global ? "global" : "project";
  const targets = opts.targets.length > 0 ? opts.targets : detectTargets(opts.root);
  const byFile = new Map<string, { loc: ConfigLocation; targets: Target[] }>();
  for (const t of targets) {
    const loc = location(t, scope, opts.root);
    const seen = byFile.get(loc.file);
    if (seen) seen.targets.push(t);
    else byFile.set(loc.file, { loc, targets: [t] });
  }
  const changes: Change[] = [];
  for (const [file, { loc, targets: ts }] of byFile) {
    const before = existsSync(file) ? readFileSync(file, "utf8") : null;
    const entry = snippet(loc, loc.entry(opts.command));
    let after: string | null;
    try {
      after = editConfig(loc, before, install, opts.command);
    } catch (err) {
      if (!(err instanceof JsonEditError || err instanceof TomlEditError)) throw err;
      changes.push({ file, action: "refused", targets: ts, reason: `${err.message}; ${install ? "add" : "remove"} this by hand:\n${entry}` });
      continue;
    }
    if (after === null || after === before) {
      changes.push({ file, action: "unchanged", targets: ts });
      continue;
    }
    // a file skim created (no backup of an earlier version) is deleted when uninstall empties it
    if (!install && emptyConfig(loc, after) && !existsSync(file + BACKUP_SUFFIX)) {
      changes.push({ file, action: "delete", targets: ts });
      continue;
    }
    changes.push({ file, action: !install ? "remove" : before === null ? "create" : "update", targets: ts, text: after, ...(install ? { entry } : {}) });
  }
  if (scope === "project") {
    for (const name of DOC_FILES) {
      const file = join(opts.root, name);
      if (!existsSync(file)) continue;
      const before = readFileSync(file, "utf8");
      const after = editDoc(before, install);
      changes.push(after === before ? { file, action: "unchanged", targets: [] } : { file, action: install ? "update" : "remove", targets: [], text: after, ...(install ? { entry: DOC_LINE } : {}) });
    }
  }
  return changes;
}

/** Writes the planned changes; an existing file is copied to <file>.skim-bak before skim first edits it. */
export function applyChanges(changes: readonly Change[]): void {
  for (const c of changes) {
    if (c.action === "unchanged" || c.action === "refused") continue;
    if (existsSync(c.file) && !existsSync(c.file + BACKUP_SUFFIX) && c.action !== "delete") copyFileSync(c.file, c.file + BACKUP_SUFFIX);
    if (c.action === "delete") {
      rmSync(c.file);
      continue;
    }
    mkdirSync(dirname(c.file), { recursive: true });
    writeFileSync(c.file, c.text!);
  }
}

export function describeChanges(changes: readonly Change[], dryRun: boolean): string {
  const lines: string[] = [dryRun ? "planned changes (dry run, nothing written):" : "changes:"];
  for (const c of changes) {
    const who = c.targets.length > 0 ? ` [${c.targets.join(", ")}]` : "";
    lines.push(`  ${c.action.padEnd(9)} ${c.file}${who}`);
    if (c.entry !== undefined) lines.push(...c.entry.split("\n").map((l) => `      ${l}`));
    if (c.reason !== undefined) lines.push(...c.reason.split("\n").map((l) => `      ${l}`));
  }
  return `${lines.join("\n")}\n`;
}
