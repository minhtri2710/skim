/**
 * Persistent MCP benchmark: bun run bench:mcp <work-dir> --bin <skim binary> --label <name> [--reps n] [--index-reps n] [--only name,...]
 *
 * For each pinned repo (<work-dir>/repos/<name>) a scratch copy is made under <work-dir>/mcp/<label>/<name>, so
 * edits and indexes never touch the clones; the repos are only read, never built or run. One server per phase:
 * cold (no index: the first call builds it), warm (a new server over the index) and persistent (the same server,
 * --reps calls per question). Initialize is timed apart from the calls. Each call records wall time, response size
 * and whether the answer is valid (no error, within its budget, expected kind, same data on every repetition);
 * the server's RSS is sampled after each call and its peak read from /usr/bin/time. An edit, a TS/JS export change, a rename and a delete
 * are then answered incrementally by the same server. The questions are picked once from the first build's index
 * into <work-dir>/mcp/targets.json, so every build answers the same ones. Before the server phases, the CLI
 * index is timed --index-reps times cold (no .skim) and warm (unchanged tree), with peak RSS from /usr/bin/time.
 * When the incremental and fresh facts differ, both copies are kept for diffing. Results: <work-dir>/mcp/<label>.json.
 */
import { createHash } from "node:crypto";
import { Database } from "bun:sqlite";
import { cpSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { median } from "./exec.ts";

const REPOS = ["ts-realworld", "ts-outline", "py-fastapi-template", "go-gin-realworld", "java-petclinic", "java-owasp-benchmark"];
const TEST_FILE = /(^|\/)(test|tests|__tests__|spec|e2e)\/|\.(test|spec)\.[cm]?[jt]sx?$|_test\.(go|py)$|(^|\/)test_[^/]*\.py$|Tests?\.java$/;
const BUDGET = 2048;
/** Per-call cap, as run.ts caps each run: a cold first call builds the whole index. */
const CALL_TIMEOUT_MS = 600_000;
/** Every row of each fact table of schema v1 that indexing writes (findings, verdicts and the caches are left out). */
const FACT_QUERIES = [
  "SELECT * FROM projects",
  "SELECT * FROM files",
  "SELECT * FROM symbols",
  "SELECT * FROM edges",
  "SELECT * FROM refs",
  "SELECT * FROM effects",
  "SELECT * FROM entry_points",
  "SELECT * FROM services",
  "SELECT * FROM components",
  "SELECT * FROM routes",
];

interface Targets {
  file: string;
  symbol: string;
  search: string;
}

interface Question {
  name: string;
  tool: string;
  args: Record<string, unknown>;
  /** Allowed data.kind of an explore answer. */
  kinds?: string[];
}

interface CallResult {
  ms: number;
  textBytes: number;
  structuredBytes: number;
  ok: boolean;
  problem: string | null;
  kind: string | null;
  dataHash: string;
  rssBytes: number | null;
}

function parseArgs(argv: string[]) {
  const flag = (name: string) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);
  const work = argv[0];
  const bin = flag("--bin");
  const label = flag("--label");
  if (work === undefined || bin === undefined || label === undefined || !existsSync(join(work, "repos"))) {
    console.error("usage: bun run bench:mcp <work-dir> --bin <skim binary> --label <name> [--reps n] [--index-reps n] [--only name,...]");
    process.exit(2);
  }
  return { work, bin, label, reps: Number(flag("--reps") ?? 5), indexReps: Number(flag("--index-reps") ?? 3), only: flag("--only")?.split(",") ?? null };
}

/** The first non-test callable in hash order, its file, and a prefix of its name as search text. */
function pickTargets(root: string): Targets {
  const db = new Database(join(root, ".skim", "skim.db"));
  const rank = (id: string) => createHash("sha1").update(id).digest("hex");
  const f = db
    .query<{ id: string; name: string; file: string }, []>("SELECT id, name, file FROM symbols WHERE kind IN ('function', 'method', 'arrow', 'route-handler')")
    .all()
    .filter((s) => !TEST_FILE.test(s.file) && !s.id.includes("<") && s.name.length >= 4)
    .sort((a, b) => rank(a.id).localeCompare(rank(b.id)))[0];
  db.close();
  if (f === undefined) throw new Error(`no function to sample in ${root}`);
  return { file: f.file, symbol: `${f.file}:${f.id.slice(f.id.indexOf("#") + 1)}`, search: f.name.slice(0, Math.max(3, Math.ceil(f.name.length * 0.6))).toLowerCase() };
}

function questions(t: Targets): Question[] {
  return [
    { name: "explore-repo", tool: "skim_explore", args: {}, kinds: ["repo"] },
    { name: "explore-file", tool: "skim_explore", args: { scope: t.file }, kinds: ["file"] },
    { name: "explore-symbol", tool: "skim_explore", args: { query: t.symbol }, kinds: ["symbol"] },
    { name: "explore-search", tool: "skim_explore", args: { query: t.search }, kinds: ["search", "symbol", "ambiguous"] },
    { name: "context", tool: "skim_context", args: { target: t.symbol, budget: BUDGET } },
    { name: "trace-callers", tool: "skim_trace", args: { mode: "callers", target: t.symbol, depth: 2, budget: BUDGET } },
  ];
}

function rssOf(pid: number | null): number | null {
  if (pid === null) return null;
  const child = Bun.spawnSync(["pgrep", "-P", String(pid)]).stdout.toString().trim().split("\n")[0];
  const r = Bun.spawnSync(["ps", "-o", "rss=", "-p", child || String(pid)]).stdout.toString().trim();
  return r === "" ? null : Number(r) * 1024;
}

/** A scratch copy of a pinned clone, without any index a run left in the clone (run.ts indexes clones in place). */
function copyRepo(work: string, name: string, to: string): void {
  rmSync(to, { recursive: true, force: true });
  cpSync(join(work, "repos", name), to, { recursive: true, filter: (src) => !src.split("/").includes(".skim") });
}

/** Every row of the fact tables, each table's rows sorted as JSON: equal for equal facts whatever the insert order. */
function factDump(root: string): { rows: Record<string, number>; hash: string } {
  const db = new Database(join(root, ".skim", "skim.db"));
  const hash = createHash("sha256");
  const counts: Record<string, number> = {};
  for (const q of FACT_QUERIES) {
    const table = q.slice("SELECT * FROM ".length);
    const rows = db.query<Record<string, unknown>, []>(q).all().map((r) => JSON.stringify(r)).sort();
    counts[table] = rows.length;
    hash.update(`${table}\n${rows.join("\n")}\n`);
  }
  db.close();
  return { rows: counts, hash: hash.digest("hex").slice(0, 16) };
}

/** Only TS/JS files take the export change: it adds a public export, which changes what importers can see. */
const EXPORTABLE = /\.[cm]?[jt]sx?$/;

/** The edit, export, rename and delete the incremental phase applies, on any copy of the repo. */
function mutate(root: string, file: string, step: "edit" | "export" | "rename" | "delete"): string {
  const abs = (f: string) => join(root, f);
  const renamed = file.replace(/(\.[^./]+)$/, ".renamed$1");
  if (step === "edit") writeFileSync(abs(file), `${readFileSync(abs(file), "utf8")}\n`);
  else if (step === "export") writeFileSync(abs(file), `${readFileSync(abs(file), "utf8")}\nexport const skimBenchExport = 1;\n`);
  else if (step === "rename") renameSync(abs(file), abs(renamed));
  else rmSync(abs(renamed));
  return renamed;
}

class Server {
  private stderr = "";
  private constructor(
    readonly client: Client,
    readonly transport: StdioClientTransport,
    readonly initMs: number,
  ) {}

  static async start(bin: string, root: string, home: string): Promise<Server> {
    const transport = new StdioClientTransport({
      command: "/usr/bin/time",
      args: ["-l", bin, "mcp", "--root", root],
      env: { PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: home, TMPDIR: process.env.TMPDIR ?? "/tmp", LANG: "en_US.UTF-8", NO_COLOR: "1" },
      stderr: "pipe",
    });
    const client = new Client({ name: "skim-bench", version: "0" });
    const t0 = performance.now();
    await client.connect(transport);
    const server = new Server(client, transport, Math.round(performance.now() - t0));
    transport.stderr?.on("data", (c: Buffer) => {
      server.stderr += c.toString();
    });
    return server;
  }

  async call(q: Question): Promise<CallResult> {
    const t0 = performance.now();
    const r = (await this.client.callTool({ name: q.tool, arguments: q.args }, undefined, { timeout: CALL_TIMEOUT_MS })) as { content: { text: string }[]; structuredContent?: { data?: { kind?: string } }; isError?: boolean };
    const ms = Math.round(performance.now() - t0);
    const text = r.content.map((c) => c.text).join("\n");
    const structured = JSON.stringify(r.structuredContent ?? null);
    const kind = r.structuredContent?.data?.kind ?? null;
    const budget = (q.args.budget as number | undefined) ?? BUDGET;
    let problem: string | null = null;
    if (r.isError) problem = `error: ${text.slice(0, 200)}`;
    else if (Math.ceil(text.length / 4) > budget) problem = `text over budget: ${Math.ceil(text.length / 4)} > ${budget}`;
    else if (Math.ceil(structured.length / 4) > budget) problem = `structured over budget: ${Math.ceil(structured.length / 4)} > ${budget}`;
    else if (q.kinds !== undefined && (kind === null || !q.kinds.includes(kind))) problem = `kind ${kind} not in ${q.kinds.join("|")}`;
    return {
      ms,
      textBytes: Buffer.byteLength(text),
      structuredBytes: Buffer.byteLength(structured),
      ok: problem === null,
      problem,
      kind: typeof kind === "string" ? kind : null,
      dataHash: createHash("sha1").update(structured).digest("hex").slice(0, 12),
      rssBytes: rssOf(this.transport.pid),
    };
  }

  /** Closes the server and returns its peak RSS from /usr/bin/time. */
  async close(): Promise<number | null> {
    await this.client.close();
    for (let i = 0; i < 50 && !/maximum resident set size/.test(this.stderr); i++) await Bun.sleep(20);
    const m = /(\d+)\s+maximum resident set size/.exec(this.stderr);
    return m ? Number(m[1]) : null;
  }
}

const summarize = (runs: CallResult[]) => {
  const ms = runs.map((r) => r.ms).sort((a, b) => a - b);
  const pick = (p: number) => ms[Math.min(ms.length - 1, Math.floor(p * ms.length))] ?? null;
  return {
    n: runs.length,
    medianMs: median(ms),
    p90Ms: pick(0.9),
    minMs: ms[0] ?? null,
    maxMs: ms.at(-1) ?? null,
    textBytes: runs[0]?.textBytes ?? null,
    structuredBytes: runs[0]?.structuredBytes ?? null,
    kind: runs[0]?.kind ?? null,
    ok: runs.every((r) => r.ok),
    stable: new Set(runs.map((r) => r.dataHash)).size === 1,
    problems: [...new Set(runs.flatMap((r) => (r.problem ? [r.problem] : [])))],
    dataHash: runs[0]?.dataHash ?? null,
  };
};

/** One CLI index run: wall time and peak RSS (from /usr/bin/time -l), and whether it exited 0. */
function timedIndex(bin: string, root: string): { ms: number; peakRssBytes: number | null; ok: boolean } {
  const t0 = performance.now();
  const r = Bun.spawnSync(["/usr/bin/time", "-l", bin, "index", "--root", root], { stdout: "ignore", stderr: "pipe" });
  const ms = Math.round(performance.now() - t0);
  const m = /(\d+)\s+maximum resident set size/.exec(r.stderr.toString());
  return { ms, peakRssBytes: m ? Number(m[1]) : null, ok: r.exitCode === 0 };
}

function indexRuns(args: ReturnType<typeof parseArgs>, root: string) {
  const cold = [];
  const warm = [];
  for (let i = 0; i < args.indexReps; i++) {
    rmSync(join(root, ".skim"), { recursive: true, force: true });
    cold.push(timedIndex(args.bin, root));
    warm.push(timedIndex(args.bin, root));
  }
  const stat = (runs: ReturnType<typeof timedIndex>[]) => ({
    n: runs.length,
    medianMs: median(runs.map((r) => r.ms)),
    msRuns: runs.map((r) => r.ms),
    maxPeakRssBytes: Math.max(...runs.map((r) => r.peakRssBytes ?? 0)),
    ok: runs.every((r) => r.ok),
  });
  rmSync(join(root, ".skim"), { recursive: true, force: true });
  return { cold: stat(cold), warm: stat(warm) };
}

async function benchRepo(args: ReturnType<typeof parseArgs>, name: string, targets: Targets) {
  const root = join(args.work, "mcp", args.label, name);
  const home = join(args.work, "home");
  copyRepo(args.work, name, root);
  const qs = questions(targets);
  const index = indexRuns(args, root);

  // cold: no index; the first answer builds it
  let s = await Server.start(args.bin, root, home);
  const cold = { initMs: s.initMs, first: await s.call(qs[0]!), peakRssBytes: 0 as number | null };
  cold.peakRssBytes = await s.close();

  // warm: a new server over the existing index, one call of each question
  s = await Server.start(args.bin, root, home);
  const warm: Record<string, CallResult> = {};
  for (const q of qs) warm[q.name] = await s.call(q);
  const warmInitMs = s.initMs;
  const warmPeak = await s.close();

  // persistent: one server, reps calls per question, interleaved
  s = await Server.start(args.bin, root, home);
  const runs: Record<string, CallResult[]> = Object.fromEntries(qs.map((q) => [q.name, []]));
  for (let i = 0; i < args.reps; i++) for (const q of qs) runs[q.name]!.push(await s.call(q));
  const rss = Object.values(runs).flat().map((r) => r.rssBytes).filter((r): r is number => r !== null);

  // incremental: an edit, a rename and a delete of the sampled file, each answered by the same server; then its
  // index must hold the same facts as a fresh index of a copy given the same changes
  const incremental: Record<string, CallResult> = {};
  mutate(root, targets.file, "edit");
  incremental.edit = await s.call(qs[1]!);
  const exported = EXPORTABLE.test(targets.file);
  if (exported) {
    mutate(root, targets.file, "export");
    incremental.export = await s.call(qs[1]!);
  }
  const renamed = mutate(root, targets.file, "rename");
  incremental.rename = await s.call({ ...qs[1]!, args: { scope: renamed } });
  mutate(root, targets.file, "delete");
  incremental.delete = await s.call(qs[0]!);
  const persistentPeak = await s.close();
  const fresh = `${root}-fresh`;
  copyRepo(args.work, name, fresh);
  for (const step of exported ? (["edit", "export", "rename", "delete"] as const) : (["edit", "rename", "delete"] as const)) mutate(fresh, targets.file, step);
  Bun.spawnSync([args.bin, "index", "--root", fresh], { stdout: "ignore", stderr: "ignore" });
  const parity = { incremental: factDump(root), fresh: factDump(fresh) };
  if (parity.incremental.hash === parity.fresh.hash) {
    rmSync(root, { recursive: true, force: true });
    rmSync(fresh, { recursive: true, force: true });
  }
  return {
    targets,
    index,
    cold: { initMs: cold.initMs, firstCallMs: cold.first.ms, ok: cold.first.ok, problem: cold.first.problem, peakRssBytes: cold.peakRssBytes },
    warm: { initMs: warmInitMs, peakRssBytes: warmPeak, calls: Object.fromEntries(Object.entries(warm).map(([k, r]) => [k, { ms: r.ms, ok: r.ok, problem: r.problem, kind: r.kind, dataHash: r.dataHash }])) },
    persistent: { initMs: s.initMs, peakRssBytes: persistentPeak, maxSampledRssBytes: rss.length > 0 ? Math.max(...rss) : null, questions: Object.fromEntries(Object.entries(runs).map(([k, v]) => [k, summarize(v)])) },
    incremental: Object.fromEntries(Object.entries(incremental).map(([k, r]) => [k, { ms: r.ms, ok: r.ok, problem: r.problem, kind: r.kind }])),
    parity: { equal: parity.incremental.hash === parity.fresh.hash, ...parity },
  };
}

async function main(): Promise<void> {
  const args = parseArgs(Bun.argv.slice(2));
  const dir = join(args.work, "mcp");
  mkdirSync(join(args.work, "home"), { recursive: true });
  mkdirSync(dir, { recursive: true });
  const targetsPath = join(dir, "targets.json");
  const all: Record<string, Targets> = existsSync(targetsPath) ? JSON.parse(readFileSync(targetsPath, "utf8")) : {};
  const out: Record<string, unknown> = {};
  for (const name of REPOS.filter((r) => args.only === null || args.only.includes(r))) {
    if (!existsSync(join(args.work, "repos", name))) {
      out[name] = { error: "clone missing" };
      continue;
    }
    if (all[name] === undefined) {
      // picked from an index of a scratch copy built by this binary, once for every later build
      const pickRoot = join(dir, "pick", name);
      copyRepo(args.work, name, pickRoot);
      Bun.spawnSync([args.bin, "index", "--root", pickRoot], { stdout: "ignore", stderr: "ignore" });
      all[name] = pickTargets(pickRoot);
      rmSync(pickRoot, { recursive: true, force: true });
      writeFileSync(targetsPath, `${JSON.stringify(all, null, 2)}\n`);
    }
    console.error(`== ${name}`);
    out[name] = await benchRepo(args, name, all[name]!);
  }
  const result = { label: args.label, bin: args.bin, reps: args.reps, indexReps: args.indexReps, budget: BUDGET, generatedAt: new Date().toISOString(), loadAvg: Bun.spawnSync(["sysctl", "-n", "vm.loadavg"]).stdout.toString().trim(), repos: out };
  writeFileSync(join(dir, `${args.label}.json`), `${JSON.stringify(result, null, 2)}\n`);
  console.error(`wrote ${join(dir, `${args.label}.json`)}`);
}

await main();
