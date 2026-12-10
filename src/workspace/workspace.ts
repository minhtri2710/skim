import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { isAbsolute, join, relative, resolve, sep } from "node:path";
import { parse } from "yaml";
import { z } from "zod";
import { loadRulesConfig, type RulesConfig } from "../rules/config.ts";
import { sortBy } from "../sort.ts";

export const WORKSPACE_FILE = "skim.workspace.yaml";

/** Directories a walk outside git never enters. */
const WALK_SKIP = new Set([".git", "node_modules", ".skim", "dist", "build", "vendor", "target"]);
/** Path segments that are never project files, even when git tracks them: installed packages and skim's own state. */
const NEVER = new Set(["node_modules", ".skim"]);

const WorkspaceFileSchema = z
  .object({
    projects: z
      .array(
        z
          .object({
            name: z.string().regex(/^[A-Za-z0-9][\w.-]*$/, "use letters, digits, '.', '_' or '-', starting with a letter or digit"),
            path: z.string().min(1),
          })
          .strict(),
      )
      .min(1),
    /** Hosts each service is reached at, for linking outbound HTTP calls: { payments: [payments.internal] }. */
    services: z.record(z.string(), z.array(z.string().min(1))).default({}),
  })
  .strict()
  .superRefine((w, ctx) => {
    const seen = new Set<string>();
    w.projects.forEach((p, i) => {
      if (seen.has(p.name)) ctx.addIssue({ code: "custom", path: ["projects", i, "name"], message: `duplicate project name "${p.name}"` });
      seen.add(p.name);
    });
  });

export interface WorkspaceProject {
  /** "" for the implicit single project; otherwise the configured name. */
  readonly name: string;
  /** The configured path as written (posix), "." for the implicit project. */
  readonly path: string;
  /** Absolute real path of the project directory. */
  readonly root: string;
  /** Logical path prefix of its files: "" or "<name>/". */
  readonly prefix: string;
}

/**
 * One or more projects analyzed into one index at <root>/.skim/skim.db. A file's logical path is
 * join(project.name, relpath): the one path used for targets, ids and output.
 */
export interface Workspace {
  readonly root: string;
  /** Sorted by name. */
  readonly projects: readonly WorkspaceProject[];
  /** <root>/.skim-rules.yaml (defaults without the file). */
  readonly config: RulesConfig;
  /** Hosts by service name from skim.workspace.yaml. */
  readonly serviceHosts: Readonly<Record<string, readonly string[]>>;
  /** The project owning a logical path, or null. */
  projectOf(logical: string): WorkspaceProject | null;
  /** Absolute path of a logical path; throws when no project owns it. */
  absPath(logical: string): string;
  /** Logical path of an absolute path, or null when it lies outside every project. */
  fromAbsolute(path: string): string | null;
}

function toPosix(p: string): string {
  return sep === "/" ? p : p.split(sep).join("/");
}

/** Project-relative posix path of an absolute path, or null when outside the directory. */
function inside(dir: string, path: string): string | null {
  const rel = toPosix(relative(dir, path));
  return rel === ".." || rel.startsWith("../") || isAbsolute(rel) ? null : rel;
}

function readWorkspaceFile(root: string): z.infer<typeof WorkspaceFileSchema> | null {
  const file = join(root, WORKSPACE_FILE);
  if (!existsSync(file)) return null;
  const result = WorkspaceFileSchema.safeParse(parse(readFileSync(file, "utf8")) ?? {});
  if (!result.success) {
    const issues = result.error.issues.map((i) => `  ${i.path.join(".") || "(root)"}: ${i.message}`).join("\n");
    throw new Error(`invalid ${WORKSPACE_FILE}:\n${issues}`);
  }
  return result.data;
}

/** Loads the workspace at root: <root>/skim.workspace.yaml, or the implicit workspace of one project "" at ".". */
export function loadWorkspace(rootDir: string): Workspace {
  const root = realpathSync(rootDir);
  const file = readWorkspaceFile(root);
  const declared = file?.projects ?? [{ name: "", path: "." }];
  const projects = sortBy(
    declared.map((p): WorkspaceProject => {
      const dir = resolve(root, p.path);
      if (!existsSync(dir) || !statSync(dir).isDirectory()) throw new Error(`${WORKSPACE_FILE}: project "${p.name}" path ${p.path} is not a directory`);
      return { name: p.name, path: toPosix(p.path), root: realpathSync(dir), prefix: p.name === "" ? "" : `${p.name}/` };
    }),
    (p) => [p.name],
  );
  for (const a of projects) {
    for (const b of projects) {
      if (a !== b && inside(a.root, b.root) !== null) {
        throw new Error(`${WORKSPACE_FILE}: project "${b.name}" (${b.path}) lies inside project "${a.name}" (${a.path}); project directories must not nest`);
      }
    }
  }
  const projectOf = (logical: string) => projects.find((p) => p.prefix === "" || logical.startsWith(p.prefix)) ?? null;
  return {
    root,
    projects,
    config: loadRulesConfig(root),
    serviceHosts: file?.services ?? {},
    projectOf,
    absPath(logical) {
      const p = projectOf(logical);
      if (!p) throw new Error(`no workspace project owns ${logical}`);
      return join(p.root, logical.slice(p.prefix.length));
    },
    fromAbsolute(path) {
      const candidates = [resolve(path)];
      if (existsSync(path)) candidates.push(realpathSync(path));
      for (const c of candidates) {
        for (const p of projects) {
          const rel = inside(p.root, c);
          if (rel !== null) return p.prefix + rel;
        }
      }
      return null;
    },
  };
}

function gitFiles(dir: string): string[] | null {
  let probe;
  try {
    probe = Bun.spawnSync(["git", "rev-parse", "--is-inside-work-tree"], { cwd: dir, stdout: "pipe", stderr: "pipe" });
  } catch {
    return null; // git is not installed
  }
  if (probe.exitCode !== 0 || probe.stdout.toString().trim() !== "true") return null;
  const r = Bun.spawnSync(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], { cwd: dir, stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`git ls-files failed in ${dir}: ${r.stderr.toString().trim()}`);
  // paths are relative to cwd; deleted tracked files, submodules and untracked directories are not regular files
  return r.stdout
    .toString()
    .split("\0")
    .filter((f) => f !== "" && !f.endsWith("/"))
    .filter((f) => {
      try {
        return statSync(join(dir, f)).isFile();
      } catch {
        return false;
      }
    });
}

function walkFiles(dir: string): string[] {
  const out: string[] = [];
  const walk = (abs: string, rel: string): void => {
    for (const entry of readdirSync(abs, { withFileTypes: true })) {
      const childRel = rel === "" ? entry.name : `${rel}/${entry.name}`;
      const childAbs = join(abs, entry.name);
      if (entry.isDirectory()) {
        if (!WALK_SKIP.has(entry.name)) walk(childAbs, childRel);
      } else if (entry.isFile() || (entry.isSymbolicLink() && existsSync(childAbs) && statSync(childAbs).isFile())) {
        out.push(childRel);
      }
    }
  };
  walk(dir, "");
  return out;
}

/**
 * Files of a project as sorted project-relative posix paths: inside a git work tree the tracked and
 * untracked-but-not-ignored files, otherwise a walk that skips build and dependency directories.
 * Paths under node_modules or .skim and paths whose logical path matches a config exclude are dropped.
 */
export function discoverFiles(ws: Workspace, project: WorkspaceProject): string[] {
  const exclude = ws.config.exclude.map((r) => new RegExp(r));
  const files = (gitFiles(project.root) ?? walkFiles(project.root))
    .map(toPosix)
    .filter((f) => !f.split("/").some((s) => NEVER.has(s)))
    .filter((f) => !exclude.some((re) => re.test(project.prefix + f)));
  return sortBy([...new Set(files)], (f) => [f]);
}
