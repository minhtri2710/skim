/**
 * A minimal TOML editor for one table: adds, replaces or removes [<name>] (with its subtables
 * [<name>.*]) and leaves every other byte untouched. It refuses files that define the table in a form it
 * cannot edit safely: arrays of tables, inline tables, or dotted keys reaching into it.
 */

export class TomlEditError extends Error {}

interface Line {
  start: number;
  end: number;
  text: string;
  /** Normalized header name of a [table] line, "[[...]]" headers prefixed with "[[". */
  header?: string;
  /** The line starts inside a multi-line string. */
  quoted: boolean;
}

function normalizeKey(raw: string): string {
  return raw
    .split(".")
    .map((s) => s.trim().replace(/^"(.*)"$|^'(.*)'$/, "$1$2"))
    .join(".");
}

/** Lines outside multi-line strings, with table headers recognized. */
function scan(text: string): Line[] {
  const lines: Line[] = [];
  let pos = 0;
  let inString: string | null = null;
  while (pos < text.length) {
    const nl = text.indexOf("\n", pos);
    const end = nl === -1 ? text.length : nl + 1;
    const line = text.slice(pos, end);
    const entry: Line = { start: pos, end, text: line, quoted: inString !== null };
    if (inString === null) {
      const h = /^\s*(\[\[?)\s*([^\]]+?)\s*\]\]?\s*(#.*)?$/.exec(line.replace(/\r?\n$/, ""));
      if (h) entry.header = (h[1] === "[[" ? "[[" : "") + normalizeKey(h[2]!);
    }
    for (const delim of ['"""', "'''"]) {
      if (inString !== null && inString !== delim) continue;
      const count = line.split(delim).length - 1;
      if (count % 2 === 1) inString = inString === null ? delim : null;
    }
    lines.push(entry);
    pos = end;
  }
  return lines;
}

function belongs(header: string, name: string): boolean {
  return header === name || header.startsWith(`${name}.`);
}

/** Throws TomlEditError when [name] is defined in a form other than plain [name] / [name.*] tables. */
function assertEditable(lines: readonly Line[], name: string): void {
  /** True when a table or key named n is name itself, inside it, or one of its ancestors. */
  const overlaps = (n: string) => belongs(n, name) || belongs(name, n);
  let table = "";
  for (const l of lines) {
    if (l.quoted) continue;
    if (l.header !== undefined) {
      if (l.header.startsWith("[[") && overlaps(l.header.slice(2))) throw new TomlEditError(`array of tables [[${l.header.slice(2)}]] cannot be edited safely`);
      table = l.header;
      continue;
    }
    // keys inside [name] itself are replaced with the table; elsewhere a key reaching name is an inline table or dotted key
    if (belongs(table, name)) continue;
    const key = /^\s*([A-Za-z0-9_\-."' ]+?)\s*=/.exec(l.text);
    if (!key) continue;
    const full = normalizeKey(table === "" ? key[1]! : `${table}.${key[1]!}`);
    if (overlaps(full)) throw new TomlEditError(`${full} is defined as an inline table or dotted key, which cannot be edited safely`);
  }
}

function blocks(lines: readonly Line[], name: string): { start: number; end: number }[] {
  const out: { start: number; end: number }[] = [];
  let open: number | null = null;
  for (let i = 0; i <= lines.length; i++) {
    const l = lines[i];
    if (l === undefined || l.header !== undefined) {
      if (open !== null) out.push({ start: open, end: i });
      open = l !== undefined && belongs(l.header!, name) ? i : null;
    }
  }
  return out;
}

/** The text with [name] set to content (the table body after its header line); other bytes kept. */
export function setTable(text: string, name: string, body: string): string {
  const lines = scan(text);
  assertEditable(lines, name);
  const table = `[${name}]\n${body}`;
  const found = blocks(lines, name);
  if (found.length === 0) {
    if (text === "") return table;
    return `${text}${text.endsWith("\n") ? "" : "\n"}\n${table}`;
  }
  let out = "";
  let pos = 0;
  found.forEach((b, i) => {
    const start = lines[b.start]!.start;
    const end = lines[b.end - 1]!.end;
    // keep the blank lines that separate the block from the next table
    const trailing = /\n((?:[ \t]*\r?\n)*)$/.exec(text.slice(start, end))?.[1] ?? "";
    out += text.slice(pos, start) + (i === 0 ? table + trailing : "");
    pos = end;
  });
  return out + text.slice(pos);
}

/** The text without [name] and its subtables; unchanged when absent. */
export function removeTable(text: string, name: string): string {
  const lines = scan(text);
  assertEditable(lines, name);
  const found = blocks(lines, name);
  let out = "";
  let pos = 0;
  for (const b of found) {
    let start = lines[b.start]!.start;
    const end = lines[b.end - 1]!.end;
    // a table at the end of the file also takes the blank line that setTable put before it
    if (end === text.length && text.slice(0, start).endsWith("\n\n")) start -= 1;
    out += text.slice(pos, start);
    pos = end;
  }
  return out + text.slice(pos);
}

/** True when the text has a [name] table. */
export function hasTable(text: string, name: string): boolean {
  return scan(text).some((l) => l.header !== undefined && belongs(l.header, name));
}
