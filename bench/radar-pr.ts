import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { type PrRecord, ROLES, type Role, type Sample, labelsSchema, score, validate } from "./radar-pr-score.ts";

/**
 * PR precision of skim radar change (protocol: rx-baseline-rubric.md).
 *   bun radar-pr.ts prepare <work>                                needs sample.json and fetched.json
 *   bun radar-pr.ts run <work> <baseline|candidate> <binary>      writes candidates-<role>.json
 *   bun radar-pr.ts score <work> <rubric.md> <out.json>           needs labels-1.json, labels-2.json, labels-final.json
 * Sample code is only read: git runs without hooks or user configuration, skim inside the sandbox without network.
 */
const LIMIT = 10;
const RUN_TIMEOUT_MS = 300_000;
const SOURCE = /\.(go|ts|tsx|js|mjs|cjs|py)$/;

export interface RadarCandidate {
  check: string;
  target: string;
  subject: string;
  facts: Record<string, number>;
  evidence: string[];
  context: string[];
}

export interface Unit {
  id: string;
  repo: string;
  number: number;
  check: string;
  target: string;
  statements: Omit<RadarCandidate, "check" | "target">[];
}

/**
 * The protocol's unit: one candidate per (PR, check, target), in Radar order; what Radar states about it more than once
 * is kept together. The id covers every stated fact, so a binary that states something else needs its own label.
 */
export function units(repo: string, number: number, candidates: readonly RadarCandidate[]): Unit[] {
  const merged = new Map<string, Unit>();
  for (const { check, target, subject, facts, evidence, context } of candidates) {
    const k = JSON.stringify([check, target]);
    const u = merged.get(k) ?? { id: "", repo, number, check, target, statements: [] };
    u.statements.push({ subject, facts, evidence, context });
    merged.set(k, u);
  }
  return [...merged.values()].map((u) => ({ ...u, id: createHash("sha256").update(JSON.stringify([repo, number, u.check, u.target, u.statements])).digest("hex").slice(0, 12) }));
}

/** An evidence line without its source text: "file:line", or "was file:line" for the base. */
export function location(evidence: string): string {
  const m = /^(?:was )?.+?:\d+(?= |$)/.exec(evidence);
  if (m === null) throw new Error("evidence line without a location");
  return m[0];
}

const sha256 = (path: string) => createHash("sha256").update(readFileSync(path)).digest("hex");
const json = (path: string) => JSON.parse(readFileSync(path, "utf8"));
const save = (path: string, value: unknown) => writeFileSync(path, JSON.stringify(value, null, 1) + "\n");
const slug = (p: { repo: string; number: number }) => p.repo.replace("/", "-") + "-" + p.number;

function sh(command: string[], cwd: string, env: Record<string, string>): string {
  const p = Bun.spawnSync(command, { cwd, env, stdin: "ignore", timeout: RUN_TIMEOUT_MS, killSignal: "SIGKILL" });
  if (p.exitCode !== 0) throw new Error(basename(command[0]!) + " failed (" + (p.exitCode ?? p.signalCode) + "): " + p.stderr.toString().slice(0, 600));
  return p.stdout.toString();
}

const environment = (dir: string) => ({
  PATH: "/usr/bin:/bin",
  HOME: join(dir, "home"),
  XDG_STATE_HOME: join(dir, "state"),
  GIT_CONFIG_GLOBAL: "/dev/null",
  GIT_CONFIG_NOSYSTEM: "1",
  GIT_CEILING_DIRECTORIES: dir,
  GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z",
  GIT_COMMITTER_DATE: "2026-01-01T00:00:00Z",
});

/** A repository of its own with the base snapshot as one commit and the head snapshot as the next. */
function repository(dir: string, base: string, head: string) {
  const ws = join(dir, "ws");
  for (const d of [ws, join(dir, "home"), join(dir, "state")]) mkdirSync(d, { recursive: true });
  const git = (...args: string[]) => sh(["/usr/bin/git", "-c", "core.hooksPath=/dev/null", "-c", "user.name=b", "-c", "user.email=b@x", ...args], ws, environment(dir)).trim();
  git("init", "-q");
  writeFileSync(join(ws, ".git/info/exclude"), ".skim/\n");
  const commit = (snapshot: string) => {
    for (const e of readdirSync(ws)) if (e !== ".git") rmSync(join(ws, e), { recursive: true });
    cpSync(snapshot, ws, { recursive: true });
    git("add", "-A", "-f");
    git("commit", "-q", "--no-verify", "--allow-empty", "-m", "snapshot");
    return { commit: git("rev-parse", "HEAD"), tree: git("rev-parse", "HEAD^{tree}") };
  };
  const [b, h] = [commit(base), commit(head)];
  const changed = git("diff", "--name-only", "-M", b.commit, h.commit).split("\n").filter(Boolean);
  return { base: b, head: h, changed };
}

interface Fetched {
  [sha: string]: { path?: string; commit?: string; tree?: string; error?: string };
}

type Listed = Unit & { base: string; head: string };
/** A PR during the work: the runs of the binaries that ran so far. */
type Progress = Omit<PrRecord, "runs"> & { runs: Partial<NonNullable<PrRecord["runs"]>> | null; commits: [string, string] | null; treesMatch: boolean | null };
interface Runs {
  binaries: Partial<Record<Role, { name: string; sha256: string }>>;
  prs: Progress[];
}

/** One prepared repository per eligible PR; every binary runs on its own copy of it. */
function prepare(work: string): void {
  const sample: Sample = json(join(work, "sample.json"));
  const fetched: Fetched = json(join(work, "fetched.json"));
  const prs = sample.prs.map((pin): Progress => {
    const [b, h] = [fetched[pin.base!], fetched[pin.head]];
    const record = { repo: pin.repo, number: pin.number, source: "github" as const, real: true, base: pin.base!, head: pin.head, verified: null, changedFiles: 0, sourceFiles: 0, runs: null, failure: null, commits: null, treesMatch: null };
    if (!b?.path || !h?.path || !b.commit || !h.commit) return { ...record, failure: "snapshot missing: " + (b?.error ?? h?.error ?? "not fetched") };
    const made = repository(join(work, "runs", slug(pin), "origin"), b.path, h.path);
    return {
      ...record,
      verified: { base: b.commit, head: h.commit },
      changedFiles: made.changed.length,
      sourceFiles: made.changed.filter((f) => SOURCE.test(f)).length,
      runs: {},
      commits: [made.base.commit, made.head.commit],
      treesMatch: made.base.tree === b.tree && made.head.tree === h.tree,
    };
  });
  save(join(work, "runs.json"), { binaries: {}, prs } satisfies Runs);
  for (const p of prs) console.log(slug(p), p.failure ?? p.sourceFiles + " source file(s)", "trees match:", p.treesMatch);
}

function run(work: string, role: Role, binary: string): void {
  const state: Runs = json(join(work, "runs.json"));
  const fetched: Fetched = json(join(work, "fetched.json"));
  const sandbox = resolve(import.meta.dir, "../target/arch/full/rx/rx.sb");
  const list: Listed[] = [];
  for (const p of state.prs) {
    if (p.runs === null || p.commits === null) continue;
    const top = join(work, "runs", slug(p));
    const dir = join(top, role);
    if (existsSync(dir)) throw new Error(dir + " exists");
    cpSync(join(top, "origin"), dir, { recursive: true });
    const out = sh(["/usr/bin/sandbox-exec", "-f", sandbox, binary, "radar", "change", "--base", p.commits[0], "--head", p.commits[1], "--json", "--root", join(dir, "ws")], join(dir, "ws"), environment(dir));
    writeFileSync(join(top, role + ".json"), out);
    const data = JSON.parse(out).data as { candidates: RadarCandidate[]; omissions: string[] };
    const all = units(p.repo, p.number, data.candidates);
    const kept = all.slice(0, LIMIT);
    list.push(...kept.map((u) => ({ ...u, base: fetched[p.base]!.path!, head: fetched[p.head]!.path! })));
    p.runs[role] = { candidates: kept.map((u) => u.id), unadjudicated: all.length - kept.length, omissions: data.omissions };
    console.log(slug(p), kept.length + " candidate(s), " + (all.length - kept.length) + " unadjudicated");
  }
  state.binaries[role] = { name: basename(binary), sha256: sha256(binary) };
  save(join(work, "candidates-" + role + ".json"), list);
  save(join(work, "runs.json"), state);
}

function scoreAll(work: string, rubric: string, out: string): void {
  const sample: Sample = json(join(work, "sample.json"));
  const { binaries, prs }: Runs = json(join(work, "runs.json"));
  const listed = new Map(ROLES.flatMap((r) => json(join(work, "candidates-" + r + ".json")) as Listed[]).map((u) => [u.id, u]));
  const candidates = [...listed.values()].map((u) => ({
    id: u.id,
    repo: u.repo,
    number: u.number,
    check: u.check,
    target: u.target,
    claims: u.statements.map((s) => s.subject),
    cited: [...new Set(u.statements.flatMap((s) => s.evidence.map(location)))],
  }));
  const labels = (n: string) => labelsSchema.parse(json(join(work, "labels-" + n + ".json")));
  const record = validate(
    {
      protocol: { rubricSha256: sha256(rubric), sampleSha256: sha256(join(work, "sample.json")) },
      binaries,
      prs: prs.map(({ treesMatch: _, commits: __, ...p }) => p),
      excluded: sample.excluded.map((p) => ({ repo: p.repo, number: p.number, reason: p.excluded })),
      candidates,
      labels: { first: labels("1"), second: labels("2"), final: labels("final") },
    },
    sample,
  );
  const scores = score(record);
  save(out, { ...record, scores });
  console.log(JSON.stringify(scores, null, 1));
}

if (import.meta.main) {
  const [command, work, a, b] = process.argv.slice(2);
  const role = ROLES.find((r) => r === a);
  if (command === "prepare" && work) prepare(resolve(work));
  else if (command === "run" && work && role && b) run(resolve(work), role, resolve(b));
  else if (command === "score" && work && a && b) scoreAll(resolve(work), a, b);
  else throw new Error("usage: radar-pr.ts prepare <work> | run <work> <baseline|candidate> <binary> | score <work> <rubric.md> <out.json>");
}
