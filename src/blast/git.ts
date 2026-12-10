import { existsSync, mkdtempSync, realpathSync, renameSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import { indexProject } from "../index/indexer.ts";
import { openDatabase, SKIM_DIR, type Store } from "../store/db.ts";

class GitError extends Error {}

export function git(cwd: string, args: readonly string[]): string {
  const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new GitError(`git ${args.join(" ")} failed: ${r.stderr.toString().trim()}`);
  return r.stdout.toString();
}

function tryGit(cwd: string, args: readonly string[]): string | null {
  try {
    return git(cwd, args).trim();
  } catch (err) {
    if (err instanceof GitError) return null;
    throw err;
  }
}

interface Repo {
  /** Absolute path of the git top level. */
  top: string;
  /** Path of the analyzed root inside the repo ("" when the root is the top level), posix. */
  prefix: string;
}

export function repoOf(root: string): Repo {
  const top = tryGit(root, ["rev-parse", "--show-toplevel"]);
  if (top === null) throw new GitError(`${root} is not inside a git repository`);
  const prefix = relative(realpathSync(top), realpathSync(root)).split("\\").join("/");
  return { top, prefix };
}

export function revParse(cwd: string, ref: string): string {
  const sha = tryGit(cwd, ["rev-parse", "--verify", "--quiet", `${ref}^{commit}`]);
  if (sha === null) throw new GitError(`unknown git revision "${ref}"`);
  return sha;
}

/** Default base: merge-base of HEAD with origin/main, else with main, else HEAD~1. */
export function defaultBase(cwd: string): string {
  for (const branch of ["origin/main", "main"]) {
    if (tryGit(cwd, ["rev-parse", "--verify", "--quiet", `${branch}^{commit}`]) === null) continue;
    const base = tryGit(cwd, ["merge-base", "HEAD", branch]);
    if (base !== null) return base;
  }
  return revParse(cwd, "HEAD~1");
}

export interface FileDiff {
  /** Path in the old revision, relative to the analyzed root; null for added files. */
  oldPath: string | null;
  /** Path in the new revision, relative to the analyzed root; null for deleted files. */
  newPath: string | null;
  /** Changed line ranges in the old revision (deleted or replaced lines). */
  oldRanges: { start: number; end: number }[];
  /** Changed line ranges in the new revision (added or replaced lines). */
  newRanges: { start: number; end: number }[];
}

const HUNK = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

function stripPrefix(path: string, prefix: string): string | null {
  if (prefix === "") return path;
  return path.startsWith(`${prefix}/`) ? path.slice(prefix.length + 1) : null;
}

/** Parses `git diff -U0 --no-renames` output into per-file changed ranges, relative to the analyzed root. */
export function parseDiff(text: string, prefix: string): FileDiff[] {
  const out: FileDiff[] = [];
  let cur: FileDiff | null = null;
  for (const raw of text.split("\n")) {
    if (raw.startsWith("diff --git ")) {
      cur = { oldPath: null, newPath: null, oldRanges: [], newRanges: [] };
      out.push(cur);
    } else if (cur && raw.startsWith("--- ")) {
      cur.oldPath = raw === "--- /dev/null" ? null : stripPrefix(raw.slice(6), prefix);
    } else if (cur && raw.startsWith("+++ ")) {
      cur.newPath = raw === "+++ /dev/null" ? null : stripPrefix(raw.slice(6), prefix);
    } else if (cur) {
      const m = HUNK.exec(raw);
      if (!m) continue;
      const oldStart = Number(m[1]);
      const oldCount = m[2] === undefined ? 1 : Number(m[2]);
      const newStart = Number(m[3]);
      const newCount = m[4] === undefined ? 1 : Number(m[4]);
      if (oldCount > 0) cur.oldRanges.push({ start: oldStart, end: oldStart + oldCount - 1 });
      // a pure deletion touches the line after which it happened
      cur.newRanges.push(newCount > 0 ? { start: newStart, end: newStart + newCount - 1 } : { start: Math.max(newStart, 1), end: Math.max(newStart, 1) });
    }
  }
  return out.filter((d) => d.oldPath !== null || d.newPath !== null);
}

/** Diff between base and head (a commit, or the working tree when head is null), limited to the analyzed root. */
export function diff(repo: Repo, base: string, head: string | null): FileDiff[] {
  const range = head === null ? [base] : [base, head];
  const scope = repo.prefix === "" ? [] : ["--", repo.prefix];
  const text = git(repo.top, ["-c", "core.quotepath=off", "diff", "-U0", "--no-renames", "--no-color", "--no-ext-diff", ...range, ...scope]);
  const files = parseDiff(text, repo.prefix);
  if (head !== null) return files;
  // the working tree diff omits untracked files: treat them as added
  const untracked = git(repo.top, ["ls-files", "--others", "--exclude-standard", "-z", ...scope]).split("\0").filter((f) => f !== "");
  for (const f of untracked) {
    const rel = stripPrefix(f, repo.prefix);
    if (rel !== null) files.push({ oldPath: null, newPath: rel, oldRanges: [], newRanges: [{ start: 1, end: Number.MAX_SAFE_INTEGER }] });
  }
  return files;
}

/**
 * Installed packages are untracked, so a fresh worktree has none and external calls would not resolve.
 * Link the working tree's node_modules (repo top and analyzed root) into the worktree where the commit has none.
 * Constraint: the commit is analyzed against the currently installed typings, not the ones it locked.
 */
function linkDependencies(root: string, repo: Repo, worktree: string): void {
  const pairs: [string, string][] = [[join(repo.top, "node_modules"), join(worktree, "node_modules")]];
  if (repo.prefix !== "") pairs.push([join(root, "node_modules"), join(worktree, repo.prefix, "node_modules")]);
  for (const [from, to] of pairs) {
    if (existsSync(from) && !existsSync(to) && existsSync(join(to, ".."))) symlinkSync(from, to, "dir");
  }
}

/**
 * Index of a commit, cached at <root>/.skim/<name>-<sha>.db. A cache miss checks the commit out with
 * `git worktree add --detach` into a temporary directory that is always removed afterwards, and
 * builds the cache under a temporary name before renaming it into place.
 */
export function indexAtCommit(root: string, repo: Repo, sha: string, name: string): Store {
  const dir = join(root, SKIM_DIR);
  const path = join(dir, `${name}-${sha}.db`);
  if (existsSync(path)) return openDatabase(path);
  const worktree = mkdtempSync(join(tmpdir(), "skim-worktree-"));
  const partial = `${path}.${process.pid}.partial`;
  try {
    git(repo.top, ["worktree", "add", "--detach", "--quiet", worktree, sha]);
    linkDependencies(root, repo, worktree);
    const store = openDatabase(partial);
    try {
      indexProject(join(worktree, repo.prefix), store);
      store.db.run("PRAGMA wal_checkpoint(TRUNCATE)");
      store.db.run("PRAGMA journal_mode = DELETE");
    } finally {
      store.close();
    }
    renameSync(partial, path);
  } finally {
    rmSync(partial, { force: true });
    rmSync(`${partial}-wal`, { force: true });
    rmSync(`${partial}-shm`, { force: true });
    tryGit(repo.top, ["worktree", "remove", "--force", worktree]);
    rmSync(worktree, { recursive: true, force: true });
    tryGit(repo.top, ["worktree", "prune"]);
  }
  return openDatabase(path);
}
