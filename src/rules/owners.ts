import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { git, GitError, repoOf, type Repo } from "../git.ts";
import { sha256 } from "../model.ts";
import { SKIM_DIR } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";

export interface Owner {
  owners: string[];
  source: "codeowners" | "blame";
  /** "CODEOWNERS:12" or "7 of 9 committed lines". */
  detail: string;
}

interface CodeownersRule {
  test: RegExp;
  owners: string[];
  line: number;
}

/** GitHub's lookup order: the first CODEOWNERS file found is the only one used. */
const CODEOWNERS_PATHS = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

/**
 * A CODEOWNERS pattern as a regex over repo-relative paths (gitignore-style): a leading or inner "/" anchors at the
 * repo top, otherwise it matches at any depth; "*" stays within a segment, "**" crosses segments; a match on a
 * directory covers everything under it, except "dir/*", which covers direct children only.
 */
export function codeownersPattern(pattern: string): RegExp {
  let p = pattern;
  const anchored = p.startsWith("/") || p.slice(0, -1).includes("/");
  p = p.replace(/^\//, "").replace(/\/$/, "");
  let body = "";
  for (let i = 0; i < p.length; i++) {
    const c = p[i]!;
    if (c === "*" && p[i + 1] === "*") {
      const slash = p[i + 2] === "/";
      body += slash ? "(?:.*/)?" : ".*";
      i += slash ? 2 : 1;
    } else if (c === "*") body += "[^/]*";
    else if (c === "?") body += "[^/]";
    else body += c.replace(/[.+^${}()|[\]\\]/g, "\\$&");
  }
  const tail = pattern.endsWith("/*") ? "" : "(?:/.*)?";
  return new RegExp(`^${anchored ? "" : "(?:.*/)?"}${body}${tail}$`);
}

export function parseCodeowners(text: string): CodeownersRule[] {
  return text.split(/\r?\n/).flatMap((raw, i) => {
    const l = raw.replace(/(^|\s)#.*$/, "").trim();
    if (l === "") return [];
    const [pattern, ...owners] = l.split(/\s+/);
    return [{ test: codeownersPattern(pattern!), owners, line: i + 1 }];
  });
}

/**
 * Owners of workspace files: the last matching CODEOWNERS rule (a match without owners means unowned), else the
 * author of most committed lines by git blame, cached under .skim/owners by path and content hash.
 */
export class Owners {
  private readonly repo: Repo | null;
  private readonly rules: CodeownersRule[];
  private readonly file: string | null;
  private readonly memo = new Map<string, Owner | null>();

  constructor(private readonly ws: Workspace) {
    let repo: Repo | null = null;
    try {
      repo = repoOf(ws.root);
    } catch (err) {
      if (!(err instanceof GitError)) throw err;
    }
    this.repo = repo;
    const top = repo?.top ?? ws.root;
    const found = CODEOWNERS_PATHS.find((p) => existsSync(join(top, p))) ?? null;
    this.file = found;
    this.rules = found ? parseCodeowners(readFileSync(join(top, found), "utf8")) : [];
  }

  /** True when the repository has a CODEOWNERS file. */
  get hasCodeowners(): boolean {
    return this.file !== null;
  }

  /** The CODEOWNERS owners of a file only (no blame fallback). */
  declared(file: string): Owner | null {
    const owner = this.of(file);
    return owner?.source === "codeowners" ? owner : null;
  }

  of(file: string): Owner | null {
    if (!this.memo.has(file)) this.memo.set(file, this.compute(file));
    return this.memo.get(file)!;
  }

  private compute(file: string): Owner | null {
    const abs = this.ws.absPath(file);
    const repoPath = relative(this.repo?.top ?? this.ws.root, abs).split("\\").join("/");
    let match: CodeownersRule | undefined;
    for (const r of this.rules) if (r.test.test(repoPath)) match = r;
    if (match) return match.owners.length > 0 ? { owners: match.owners, source: "codeowners", detail: `${this.file}:${match.line}` } : null;
    return this.repo ? this.blame(abs, repoPath) : null;
  }

  private blame(abs: string, repoPath: string): Owner | null {
    let content: Buffer;
    try {
      content = readFileSync(abs);
    } catch {
      return null;
    }
    const cachePath = join(this.ws.root, SKIM_DIR, "owners", `${sha256(`${repoPath}\0${sha256(content.toString("latin1"))}`)}.json`);
    if (existsSync(cachePath)) {
      try {
        return JSON.parse(readFileSync(cachePath, "utf8")) as Owner | null;
      } catch {
        // a torn cache file is recomputed
      }
    }
    let out: string;
    try {
      out = git(this.repo!.top, ["blame", "--line-porcelain", "--", repoPath]);
    } catch (err) {
      if (err instanceof GitError) return null; // untracked or outside the repo
      throw err;
    }
    const lines = new Map<string, number>();
    let total = 0;
    for (const l of out.split("\n")) {
      if (!l.startsWith("author ")) continue;
      const name = l.slice("author ".length);
      if (name === "Not Committed Yet") continue;
      total++;
      lines.set(name, (lines.get(name) ?? 0) + 1);
    }
    const [top] = [...lines].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
    const owner: Owner | null = top ? { owners: [top[0]], source: "blame", detail: `${top[1]} of ${total} committed lines` } : null;
    mkdirSync(join(cachePath, ".."), { recursive: true });
    const tmp = `${cachePath}.${process.pid}.tmp`;
    writeFileSync(tmp, `${JSON.stringify(owner)}\n`);
    renameSync(tmp, cachePath);
    return owner;
  }
}
