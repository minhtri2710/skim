import { realpathSync } from "node:fs";

export class GitError extends Error {}

export function git(cwd: string, args: readonly string[]): string {
  const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new GitError(`git ${args.join(" ")} failed: ${r.stderr.toString().trim()}`);
  return r.stdout.toString();
}

export function tryGit(cwd: string, args: readonly string[]): string | null {
  try {
    return git(cwd, args).trim();
  } catch (err) {
    if (err instanceof GitError) return null;
    throw err;
  }
}

export interface Repo {
  /** Absolute real path of the git top level. */
  top: string;
}

export function repoOf(root: string): Repo {
  const top = tryGit(root, ["rev-parse", "--show-toplevel"]);
  if (top === null) throw new GitError(`${root} is not inside a git repository`);
  return { top: realpathSync(top) };
}
