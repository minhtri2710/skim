import { parse as parseYaml } from "yaml";
import { basename } from "./scan.ts";

/** OSV ecosystem names. */
export type Ecosystem = "npm" | "PyPI" | "Go" | "crates.io" | "RubyGems";

export interface LockedPackage {
  ecosystem: Ecosystem;
  name: string;
  version: string;
  /** Lockfile (logical path) and the line that pins the package. */
  file: string;
  line: number;
}

type Parser = (text: string) => { name: string; version: string; line: number }[];

/** Line (1-based) of the first occurrence of each JSON object key, for locating packages in JSON lockfiles. */
function keyLines(text: string): Map<string, number> {
  const out = new Map<string, number>();
  text.split(/\r?\n/).forEach((l, i) => {
    const m = /^\s*"((?:[^"\\]|\\.)*)"\s*:/.exec(l);
    if (m && !out.has(m[1]!)) out.set(m[1]!, i + 1);
  });
  return out;
}

/** "@scope/name@1.2.3" -> ["@scope/name", "1.2.3"]. */
function splitAt(spec: string): [string, string] {
  const i = spec.lastIndexOf("@");
  return i <= 0 ? [spec, ""] : [spec.slice(0, i), spec.slice(i + 1)];
}

const SEMVERISH = /^\d+(\.\d+)*([-+.][\w.+-]*)?$/;

const packageLock: Parser = (text) => {
  const json = JSON.parse(text) as { packages?: Record<string, { version?: string; name?: string; link?: boolean }>; dependencies?: Record<string, unknown> };
  const lines = keyLines(text);
  const out: { name: string; version: string; line: number }[] = [];
  if (json.packages) {
    for (const [key, p] of Object.entries(json.packages)) {
      if (key === "" || p.link || !p.version || !key.includes("node_modules/")) continue;
      out.push({ name: p.name ?? key.slice(key.lastIndexOf("node_modules/") + "node_modules/".length), version: p.version, line: lines.get(key) ?? 1 });
    }
    return out;
  }
  // lockfileVersion 1: nested dependencies
  const walk = (deps: Record<string, unknown> | undefined) => {
    for (const [name, d] of Object.entries(deps ?? {})) {
      const dep = d as { version?: string; dependencies?: Record<string, unknown> };
      if (dep.version && SEMVERISH.test(dep.version)) out.push({ name, version: dep.version, line: lines.get(name) ?? 1 });
      walk(dep.dependencies);
    }
  };
  walk(json.dependencies);
  return out;
};

/** JSON with comments and trailing commas (bun.lock) to JSON. */
export function stripJsonc(text: string): string {
  let out = "";
  for (let i = 0; i < text.length; i++) {
    const c = text[i]!;
    if (c === '"') {
      let j = i + 1;
      while (j < text.length && text[j] !== '"') j += text[j] === "\\" ? 2 : 1;
      out += text.slice(i, j + 1);
      i = j;
    } else if (c === "/" && text[i + 1] === "/") {
      while (i < text.length && text[i] !== "\n") i++;
      out += "\n";
    } else if (c === "/" && text[i + 1] === "*") {
      const end = text.indexOf("*/", i + 2);
      i = end < 0 ? text.length : end + 1;
    } else if (c === ",") {
      let j = i + 1;
      while (j < text.length && /\s/.test(text[j]!)) j++;
      if (text[j] !== "}" && text[j] !== "]") out += c;
    } else out += c;
  }
  return out;
}

const bunLock: Parser = (text) => {
  const json = JSON.parse(stripJsonc(text)) as { packages?: Record<string, unknown[]> };
  const lines = keyLines(text);
  return Object.entries(json.packages ?? {}).flatMap(([key, entry]) => {
    const spec = typeof entry[0] === "string" ? entry[0] : "";
    const [name, version] = splitAt(spec);
    return SEMVERISH.test(version) ? [{ name, version, line: lines.get(key) ?? 1 }] : [];
  });
};

const yarnLock: Parser = (text) => {
  const out: { name: string; version: string; line: number }[] = [];
  let cur: { name: string; line: number; local: boolean } | null = null;
  text.split(/\r?\n/).forEach((l, i) => {
    if (l === "" || l.startsWith("#")) return;
    if (!/^\s/.test(l) && l.endsWith(":")) {
      const first = l.slice(0, -1).split(",")[0]!.trim().replace(/^"|"$/g, "");
      cur = first === "__metadata" ? null : { name: first.slice(0, first.indexOf("@", 1)), line: i + 1, local: false };
      return;
    }
    if (!cur) return;
    if (/^\s+resolution:.*@(workspace|link|portal|file):/.test(l)) cur.local = true;
    const v = /^\s+version:?\s+"?([^"\s]+)"?/.exec(l);
    if (v && !cur.local && SEMVERISH.test(v[1]!)) out.push({ name: cur.name, version: v[1]!, line: cur.line });
  });
  return out;
};

const pnpmLock: Parser = (text) => {
  const doc = parseYaml(text) as { packages?: Record<string, unknown> } | null;
  const keys = Object.keys(doc?.packages ?? {});
  const lines = new Map<string, number>();
  text.split(/\r?\n/).forEach((l, i) => {
    const m = /^ {2}['"]?([^'"\s][^'"]*?)['"]?:\s*$/.exec(l);
    if (m && !lines.has(m[1]!)) lines.set(m[1]!, i + 1);
  });
  return keys.flatMap((key) => {
    let k = key.replace(/\(.*$/, "").replace(/^\//, "");
    let name: string;
    let version: string;
    if (k.indexOf("@", 1) < 0) {
      // lockfile v5: name/version, peer suffix after "_"
      const i = k.lastIndexOf("/");
      name = k.slice(0, i);
      version = k.slice(i + 1).split("_")[0]!;
    } else {
      k = k.split("_")[0]!;
      [name, version] = splitAt(k);
    }
    return SEMVERISH.test(version) && name !== "" ? [{ name, version, line: lines.get(key) ?? 1 }] : [];
  });
};

const requirements: Parser = (text) =>
  text.split(/\r?\n/).flatMap((l, i) => {
    const m = /^\s*([A-Za-z0-9][A-Za-z0-9._-]*)(\[[^\]]*\])?\s*===?\s*([^\s;#\\,]+)/.exec(l);
    return m ? [{ name: m[1]!, version: m[3]!, line: i + 1 }] : [];
  });

/** [[package]] tables of a TOML lockfile (poetry.lock, Cargo.lock), read line by line. */
function tomlPackages(text: string, requireSource: boolean): { name: string; version: string; line: number }[] {
  const out: { name: string; version: string; line: number }[] = [];
  let cur: { name?: string; version?: string; line: number; source: boolean } | null = null;
  const flush = () => {
    if (cur?.name && cur.version && (!requireSource || cur.source)) out.push({ name: cur.name, version: cur.version, line: cur.line });
  };
  text.split(/\r?\n/).forEach((l, i) => {
    if (/^\[\[package\]\]\s*$/.test(l)) {
      flush();
      cur = { line: i + 1, source: false };
      return;
    }
    if (/^\[/.test(l)) {
      flush();
      cur = null;
      return;
    }
    if (!cur) return;
    const m = /^(name|version|source)\s*=\s*"([^"]*)"/.exec(l);
    if (m?.[1] === "name") (cur.name = m[2]!), (cur.line = i + 1);
    else if (m?.[1] === "version") cur.version = m[2]!;
    else if (m?.[1] === "source") cur.source = true;
  });
  flush();
  return out;
}

const goSum: Parser = (text) => {
  const seen = new Set<string>();
  return text.split(/\r?\n/).flatMap((l, i) => {
    const m = /^(\S+)\s+(v[^\s/]+)(\/go\.mod)?\s+h1:/.exec(l);
    if (!m || seen.has(`${m[1]}@${m[2]}`)) return [];
    seen.add(`${m[1]}@${m[2]}`);
    return [{ name: m[1]!, version: m[2]!.replace(/\+incompatible$/, ""), line: i + 1 }];
  });
};

const gemfileLock: Parser = (text) => {
  const out: { name: string; version: string; line: number }[] = [];
  let section = "";
  let inSpecs = false;
  text.split(/\r?\n/).forEach((l, i) => {
    if (/^\S/.test(l)) {
      section = l.trim();
      inSpecs = false;
      return;
    }
    if (section !== "GEM") return;
    if (/^ {2}specs:/.test(l)) inSpecs = true;
    else if (/^ {2}\S/.test(l)) inSpecs = false;
    const m = inSpecs ? /^ {4}([\w.-]+) \(([^)]+)\)\s*$/.exec(l) : null;
    if (m) out.push({ name: m[1]!, version: m[2]!.split("-")[0]!, line: i + 1 });
  });
  return out;
};

const LOCKFILES: { match: (name: string) => boolean; ecosystem: Ecosystem; parse: Parser }[] = [
  { match: (n) => n === "package-lock.json" || n === "npm-shrinkwrap.json", ecosystem: "npm", parse: packageLock },
  { match: (n) => n === "bun.lock", ecosystem: "npm", parse: bunLock },
  { match: (n) => n === "yarn.lock", ecosystem: "npm", parse: yarnLock },
  { match: (n) => n === "pnpm-lock.yaml", ecosystem: "npm", parse: pnpmLock },
  { match: (n) => /^requirements([\w.-]*)\.txt$/.test(n), ecosystem: "PyPI", parse: requirements },
  { match: (n) => n === "poetry.lock", ecosystem: "PyPI", parse: (t) => tomlPackages(t, false) },
  { match: (n) => n === "go.sum", ecosystem: "Go", parse: goSum },
  { match: (n) => n === "Cargo.lock", ecosystem: "crates.io", parse: (t) => tomlPackages(t, true) },
  { match: (n) => n === "Gemfile.lock", ecosystem: "RubyGems", parse: gemfileLock },
];

export function isLockfile(file: string): boolean {
  const name = basename(file);
  return LOCKFILES.some((l) => l.match(name));
}

/** Pinned packages of one lockfile, deduplicated by name and version; throws with the file name on malformed input. */
export function parseLockfile(file: string, text: string): LockedPackage[] {
  const kind = LOCKFILES.find((l) => l.match(basename(file)));
  if (!kind) return [];
  let rows;
  try {
    rows = kind.parse(text);
  } catch (err) {
    throw new Error(`cannot parse ${file}: ${err instanceof Error ? err.message : String(err)}`);
  }
  const seen = new Set<string>();
  const out: LockedPackage[] = [];
  for (const r of rows) {
    const key = `${r.name}@${r.version}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ ecosystem: kind.ecosystem, name: r.name, version: r.version, file, line: r.line });
  }
  return out.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : a.version < b.version ? -1 : a.version > b.version ? 1 : 0));
}
