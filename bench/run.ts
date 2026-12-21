/**
 * Benchmark runner: bun run bench <work-dir> [--bin skim] [--ref skim-ref] [--reps n] [--corpus-only] [--only name,...] [--summary path]
 *
 * --bin is the compiled skim to measure (default target/release/skim of this checkout); --ref, when given, is a second
 * skim binary whose corpus findings must equal --bin's. <work-dir> holds tools/ (each tool installed in its own subdir), repos/ (pinned clones), rules/ (the semgrep
 * registry packs, fetched once when missing so every run uses the same rules) and versions.json. Raw outputs go to
 * <work-dir>/results; the summary goes to --summary (default bench/results/summary.json).
 */
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { CORPUS_DIR, loadExpected, type Expected } from "./expected.ts";
import { median, run, type RunResult } from "./exec.ts";
import {
  CWE_BY_TAINT_RULE,
  SkimSymbols,
  dedupe,
  inScope,
  codegraphCallees,
  codegraphCallers,
  cruiseFindings,
  knipFindings,
  semgrepFamily,
  semgrepFindings,
  semgrepResults,
  skimCallees,
  skimCallers,
  skimFindings,
  srcwalkCallees,
  srcwalkCallers,
  srcwalkNextOffset,
  SCOPE,
  type Finding,
  type GraphHit,
} from "./normalize.ts";
import { jaccard, owaspScore, parseOwaspExpected, scoreEdge, scoreFindings, tallyOutcomes, type EdgeScore, type FindingScore, type OwaspRow, type Tally } from "./score.ts";

const BENCH = import.meta.dir;
const DEFAULT_SKIM = join(BENCH, "..", "target", "release", "skim");
const DEFAULT_SUMMARY = join(BENCH, "results", "summary.json");

type Analyzer = "semgrep" | "skim" | "knip" | "dependency-cruiser";
type GraphTool = "skim" | "codegraph" | "srcwalk";
const TOOLS = ["skim", "semgrep", "dependency-cruiser", "knip", "codegraph", "srcwalk"] as const;
type Tool = (typeof TOOLS)[number];
const GRAPH_TOOLS: GraphTool[] = ["skim", "codegraph", "srcwalk"];
const FINDING_CATEGORIES = ["taint", "architecture", "unused", "idempotency"] as const;
const AGREEMENT_CATEGORIES = ["taint", "architecture", "unused"] as const;
const OWASP_CWES = [89, 78, 79, 22];
const SAMPLE_SIZE = 20;

/** CWEs each tool has Java rules for. */
const OWASP_SUPPORT: Record<string, number[]> = { semgrep: [89, 78, 79, 22], skim: [89, 78, 79, 22] };

const TEST_FILE = /(^|\/)(test|tests|__tests__|spec|e2e)\/|\.(test|spec)\.[cm]?[jt]sx?$|_test\.(go|py)$|(^|\/)test_[^/]*\.py$|Tests?\.java$/;

interface Target {
  name: string;
  root: string;
  /** Corpus dir relative to bench/corpus; absent for real repos. */
  corpus?: string;
  analyzers: Analyzer[];
  callgraph: boolean;
  owasp?: boolean;
  /** Directories dependency-cruiser starts from (those that exist). */
  cruiseDirs?: string[];
  /** bench/corpus/configs/<configs> holds the target's dependency-cruiser config and, when present, its .skim-rules.yaml. */
  configs: "generic" | "architecture";
}

interface Perf {
  tool: string;
  target: string;
  phase: string;
  cold: { wallMs: number; maxRssBytes: number | null; exit: number | null; timedOut: boolean };
  warm: { medianMs: number | null; runsMs: number[]; maxRssBytes: number | null; exits: (number | null)[]; timedOut: boolean };
}

interface QueryPerf {
  tool: GraphTool;
  target: string;
  wallMs: number;
  maxRssBytes: number | null;
  ok: boolean;
}

interface Context {
  work: string;
  reps: number;
  bin: Record<Tool, string>;
  /** A reference skim binary the corpus findings of bin.skim are compared with; null for none. */
  refSkim: string | null;
  rules: { default: string; owasp: string; sha256: Record<string, string> };
  env: Record<string, string>;
  results: string;
  perf: Perf[];
  queries: QueryPerf[];
  errors: { tool: string; target: string; phase: string; message: string }[];
  findings: Finding[];
  /** tool|category pairs a tool was run on in the corpus. */
  ran: Set<string>;
  unavailable: Set<Tool>;
  edgeScores: Map<GraphTool, EdgeScore[]>;
  repos: Record<string, RepoReport>;
  owasp: { rows: (OwaspRow & { tool: string; supported: boolean })[]; cases: number } | null;
  parity: { target: string; equal: boolean; binary: number; source: number }[];
}

interface RepoReport {
  counts: Record<string, Record<string, number>>;
  agreement: { category: string; rule: string | null; a: string; b: string; both: number; onlyA: number; onlyB: number; jaccard: number | null }[];
  callgraph: {
    samples: { symbol: string; callers: Record<GraphTool, string[] | null> }[];
    pairs: { a: GraphTool; b: GraphTool; meanJaccard: number | null; identical: number; compared: number }[];
  } | null;
}

function parseArgs(argv: string[]) {
  const valued = ["--reps", "--only", "--bin", "--ref", "--summary"];
  const positional = argv.filter((a, i) => !a.startsWith("--") && !valued.includes(argv[i - 1] ?? ""));
  const flag = (name: string) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);
  const work = positional[0];
  if (work === undefined || !existsSync(join(work, "tools"))) {
    console.error("usage: bun run bench <work-dir> [--bin skim] [--ref skim-ref] [--reps n] [--corpus-only] [--only name,...]  (work-dir must hold tools/ and repos/)");
    process.exit(2);
  }
  const reps = argv.includes("--reps") ? Number(argv[argv.indexOf("--reps") + 1]) : 3;
  const only = argv.includes("--only") ? new Set(argv[argv.indexOf("--only") + 1]!.split(",")) : null;
  const skim = resolve(flag("--bin") ?? DEFAULT_SKIM);
  if (!existsSync(skim)) {
    console.error(`skim binary not found: ${skim} (build it with cargo build --release, or pass --bin)`);
    process.exit(2);
  }
  const ref = flag("--ref");
  const summary = flag("--summary");
  return { work, reps, only, corpusOnly: argv.includes("--corpus-only"), skim, ref: ref === undefined ? null : resolve(ref), summary: summary === undefined ? DEFAULT_SUMMARY : resolve(summary) };
}

async function semgrepRules(work: string) {
  const dir = join(work, "rules");
  mkdirSync(dir, { recursive: true });
  const sha256: Record<string, string> = {};
  const paths: Record<string, string> = {};
  for (const pack of ["default", "owasp-top-ten"]) {
    const path = join(dir, `p-${pack}.yaml`);
    if (!existsSync(path)) {
      const res = await fetch(`https://semgrep.dev/c/p/${pack}`);
      if (!res.ok) throw new Error(`fetching semgrep p/${pack}: HTTP ${res.status}`);
      writeFileSync(path, await res.text());
    }
    sha256[`p/${pack}`] = createHash("sha256").update(readFileSync(path)).digest("hex");
    paths[pack] = path;
  }
  return { default: paths.default!, owasp: paths["owasp-top-ten"]!, sha256 };
}

function corpusTargets(work: string): Target[] {
  const spec: [string, Analyzer[], boolean, Target["configs"]][] = [
    ["taint/ts", ["semgrep", "skim"], false, "generic"],
    ["taint/py", ["semgrep", "skim"], false, "generic"],
    ["taint/go", ["semgrep", "skim"], false, "generic"],
    ["taint/java", ["semgrep", "skim"], false, "generic"],
    ["architecture/ts", ["skim", "knip", "dependency-cruiser"], false, "architecture"],
    ["unused/ts", ["skim", "knip", "dependency-cruiser"], false, "generic"],
    ["idempotency/ts", ["skim"], false, "generic"],
    ["callgraph/ts", [], true, "generic"],
    ["callgraph/py", [], true, "generic"],
    ["callgraph/go", [], true, "generic"],
    ["callgraph/java", [], true, "generic"],
  ];
  return spec.map(([corpus, analyzers, callgraph, configs]) => ({
    name: `corpus-${corpus.replace("/", "-")}`,
    root: join(work, "targets", `corpus-${corpus.replace("/", "-")}`),
    corpus,
    analyzers,
    callgraph,
    configs,
    cruiseDirs: ["src", "test"],
  }));
}

function repoTargets(work: string): Target[] {
  const repo = (name: string, analyzers: Analyzer[], extra: Partial<Target> = {}): Target => ({
    name,
    root: join(work, "repos", name),
    analyzers,
    callgraph: true,
    configs: "generic",
    ...extra,
  });
  return [
    repo("ts-realworld", ["semgrep", "skim", "knip", "dependency-cruiser"], { cruiseDirs: ["src"] }),
    repo("ts-outline", ["semgrep", "skim", "knip", "dependency-cruiser"], { cruiseDirs: ["app", "server", "shared", "plugins"] }),
    repo("py-fastapi-template", ["semgrep", "skim"]),
    repo("go-gin-realworld", ["semgrep", "skim"]),
    repo("java-petclinic", ["semgrep", "skim"]),
    repo("java-owasp-benchmark", ["semgrep", "skim"], { callgraph: false, owasp: true }),
  ];
}

/** dependency-cruiser config of a target, kept outside the target so other tools never see it. */
const cruiseConfig = (work: string, t: Target) => join(work, "configs", `${t.name}.cjs`);

/** Copies a corpus dir to its target dir (tools write caches into the target, never into the repo). */
function prepare(work: string, t: Target): void {
  if (t.corpus !== undefined) {
    rmSync(t.root, { recursive: true, force: true });
    cpSync(join(CORPUS_DIR, t.corpus), t.root, { recursive: true });
    const skimRules = join(CORPUS_DIR, "configs", t.configs, ".skim-rules.yaml");
    if (existsSync(skimRules)) cpSync(skimRules, join(t.root, ".skim-rules.yaml"));
  }
  if (t.analyzers.includes("dependency-cruiser")) {
    mkdirSync(join(work, "configs"), { recursive: true });
    cpSync(join(CORPUS_DIR, "configs", t.configs, ".dependency-cruiser.cjs"), cruiseConfig(work, t));
  }
  for (const cache of [".skim", ".codegraph"]) rmSync(join(t.root, cache), { recursive: true, force: true });
}

const safe = (s: string) => s.replace(/[^\w.-]+/g, "_").slice(0, 120);

/** One cold run (caches cleared first) and ctx.reps warm runs; every run is recorded under results/<target>/. */
async function measure(ctx: Context, t: Target, tool: string, phase: string, cold: string[], warm: string[] | null, clear: string[] = []): Promise<RunResult> {
  for (const c of clear) rmSync(join(t.root, c), { recursive: true, force: true });
  const base = join(ctx.results, t.name, `${tool}-${phase}`);
  const first = await run(cold, t.root, `${base}-cold`, ctx.env);
  const warmRuns: RunResult[] = [];
  if (warm !== null) for (let i = 1; i <= ctx.reps; i++) warmRuns.push(await run(warm, t.root, `${base}-warm${i}`, ctx.env));
  const rss = warmRuns.map((r) => r.maxRssBytes).filter((r): r is number => r !== null);
  ctx.perf.push({
    tool,
    target: t.name,
    phase,
    cold: { wallMs: first.wallMs, maxRssBytes: first.maxRssBytes, exit: first.exit, timedOut: first.timedOut },
    warm: {
      medianMs: median(warmRuns.map((r) => r.wallMs)),
      runsMs: warmRuns.map((r) => r.wallMs),
      maxRssBytes: rss.length > 0 ? Math.max(...rss) : null,
      exits: warmRuns.map((r) => r.exit),
      timedOut: warmRuns.some((r) => r.timedOut),
    },
  });
  console.error(`  ${tool} ${phase}: cold ${first.wallMs} ms (exit ${first.exit}${first.timedOut ? ", timed out" : ""}), warm median ${median(warmRuns.map((r) => r.wallMs)) ?? "-"} ms`);
  return first;
}

/** Parses a run's stdout; a timeout or a parse failure is recorded as an error and yields null. */
function parsed<T>(ctx: Context, t: Target, tool: string, phase: string, r: RunResult, parse: (stdout: string) => T): T | null {
  if (r.timedOut) {
    ctx.errors.push({ tool, target: t.name, phase, message: "timed out (10 min cap)" });
    return null;
  }
  try {
    return parse(readFileSync(r.stdoutPath, "utf8"));
  } catch (e) {
    const stderr = readFileSync(r.stderrPath, "utf8").split("\n").filter((l) => l.trim() !== "" && !/^\s+\d+\s+[a-z ]+$/.test(l) && !/\breal\b.*\buser\b/.test(l));
    ctx.errors.push({ tool, target: t.name, phase, message: `exit ${r.exit}: ${(e as Error).message.slice(0, 200)} | ${stderr.slice(-3).join(" | ").slice(0, 400)}` });
    return null;
  }
}

async function runAnalyzers(ctx: Context, t: Target): Promise<{ semgrepRaw: string | null }> {
  let semgrepRaw: string | null = null;
  const has = (a: Analyzer) => t.analyzers.includes(a) && !ctx.unavailable.has(a);
  const category = t.corpus?.split("/")[0];
  for (const a of t.analyzers) if (category !== undefined) ctx.ran.add(`${a}|${category}`);

  if (has("semgrep")) {
    const cmd = [ctx.bin.semgrep, "scan", "--metrics", "off", "--disable-version-check", "--json", "--config", ctx.rules.default, ...(t.owasp ? ["--config", ctx.rules.owasp] : []), "."];
    const r = await measure(ctx, t, "semgrep", "scan", cmd, cmd);
    const found = parsed(ctx, t, "semgrep", "scan", r, (out) => semgrepFindings(out, t.name, dirname(ctx.rules.default)));
    if (found) ctx.findings.push(...dedupe(found));
    if (found) semgrepRaw = r.stdoutPath;
  }
  if (has("knip")) {
    const cmd = [ctx.bin.knip, "--reporter", "json", "--no-exit-code"];
    const r = await measure(ctx, t, "knip", "default", cmd, cmd);
    const found = parsed(ctx, t, "knip", "default", r, (out) => knipFindings(out, t.name));
    if (found) ctx.findings.push(...found);
    if (t.configs === "architecture" || t.corpus === undefined) {
      const cycles = [ctx.bin.knip, "--reporter", "json", "--no-exit-code", "--include", "cycles"];
      const rc = await measure(ctx, t, "knip", "cycles", cycles, null);
      const fc = parsed(ctx, t, "knip", "cycles", rc, (out) => knipFindings(out, t.name));
      if (fc) ctx.findings.push(...fc);
    }
  }
  if (has("dependency-cruiser")) {
    const dirs = (t.cruiseDirs ?? ["src"]).filter((d) => existsSync(join(t.root, d)));
    const cmd = [ctx.bin["dependency-cruiser"], ...dirs, "--config", cruiseConfig(ctx.work, t), "--output-type", "json"];
    const r = await measure(ctx, t, "dependency-cruiser", "cruise", cmd, cmd);
    const found = parsed(ctx, t, "dependency-cruiser", "cruise", r, (out) => cruiseFindings(out, t.name, t.root));
    if (found) ctx.findings.push(...found);
  }
  if (has("skim")) {
    const cmd = [ctx.bin.skim, "check", "--json"];
    const r = await measure(ctx, t, "skim", "check", cmd, cmd, [".skim"]);
    const found = parsed(ctx, t, "skim", "check", r, (out) => skimFindings(out, t.name));
    if (found) {
      ctx.findings.push(...found);
      if (t.corpus !== undefined && ctx.refSkim !== null) await parity(ctx, t, found, ctx.refSkim);
    }
  }
  return { semgrepRaw };
}

/** The measured binary and the reference binary must report the same findings. */
async function parity(ctx: Context, t: Target, binary: Finding[], ref: string): Promise<void> {
  const r = await run([ref, "check", "--json"], t.root, join(ctx.results, t.name, "skim-ref-check"), ctx.env);
  const source = parsed(ctx, t, "skim", "ref-check", r, (out) => skimFindings(out, t.name));
  if (source === null) return;
  const key = (fs: Finding[]) => fs.map((f) => `${f.rule} ${f.file}:${f.line}`).sort().join("\n");
  ctx.parity.push({ target: t.name, equal: key(binary) === key(source), binary: binary.length, source: source.length });
}

async function indexGraphs(ctx: Context, t: Target): Promise<void> {
  if (!t.analyzers.includes("skim")) await measure(ctx, t, "skim", "index", [ctx.bin.skim, "index"], [ctx.bin.skim, "index"], [".skim"]);
  if (!ctx.unavailable.has("codegraph")) await measure(ctx, t, "codegraph", "index", [ctx.bin.codegraph, "init", "-y", "."], [ctx.bin.codegraph, "sync", "."], [".codegraph"]);
}

interface Sym {
  file: string;
  name: string;
  line: number;
}

/** skim disambiguates overloads as name@line; the other tools know the plain name. */
const plain = (name: string) => name.replace(/@\d+$/, "");
const lastSegment = (name: string) => plain(name).slice(plain(name).lastIndexOf(".") + 1);

/** Callers or callees of a symbol from one tool; a failed query counts as an empty answer and is recorded. */
async function neighbours(ctx: Context, t: Target, tool: GraphTool, dir: "callers" | "callees", s: Sym, symbols: SkimSymbols): Promise<GraphHit[]> {
  const cmd =
    tool === "skim"
      ? [ctx.bin.skim, "query", dir, `${s.file}:${s.name}`, "--depth", "1", "--json"]
      : tool === "codegraph"
        ? [ctx.bin.codegraph, dir, lastSegment(s.name), "-f", s.file, "--json", "--limit", "1000"]
        : [ctx.bin.srcwalk, "trace", dir, `${s.file}:${plain(s.name)}`, "--no-budget"];
  const base = join(ctx.results, t.name, "queries", `${tool}-${dir}-${safe(`${s.file}:${s.name}`)}`);
  let r = await run(cmd, t.root, base, ctx.env);
  // srcwalk refuses a path:selector it cannot resolve to one body (interface members, overloads, decorated functions); its documented recovery is the bare name
  if (tool === "srcwalk" && r.exit !== 0) r = await run([ctx.bin.srcwalk, "trace", dir, lastSegment(s.name), "--no-budget"], t.root, `${base}-byname`, ctx.env);
  ctx.queries.push({ tool, target: t.name, wallMs: r.wallMs, maxRssBytes: r.maxRssBytes, ok: r.exit === 0 });
  if (r.exit !== 0) {
    ctx.errors.push({ tool, target: t.name, phase: `${dir} ${s.file}:${s.name}`, message: `exit ${r.exit}: ${readFileSync(r.stdoutPath, "utf8").slice(0, 200)} ${readFileSync(r.stderrPath, "utf8").split("\n")[0]?.slice(0, 200) ?? ""}` });
    return [];
  }
  const hits = parsed(ctx, t, tool, `${dir} ${s.file}:${s.name}`, r, (out) => {
    if (tool === "skim") return dir === "callees" ? skimCallees(out, symbols) : skimCallers(out);
    if (tool === "codegraph") return dir === "callees" ? codegraphCallees(out, s.file) : codegraphCallers(out, s.file, s.line);
    return dir === "callees" ? srcwalkCallees(out) : srcwalkCallers(out);
  });
  if (hits === null) return [];
  // srcwalk shows the first entries and "+N more → <command> --offset K"; its guide says to run that command for the rest
  let page = readFileSync(r.stdoutPath, "utf8");
  for (let offset = tool === "srcwalk" ? srcwalkNextOffset(page) : null, i = 2; offset !== null && i < 50; i++) {
    const next = await run([...r.command, "--offset", String(offset)], t.root, `${base}-page${i}`, ctx.env);
    page = readFileSync(next.stdoutPath, "utf8");
    hits.push(...(dir === "callees" ? srcwalkCallees(page) : srcwalkCallers(page)));
    offset = srcwalkNextOffset(page);
  }
  return hits;
}

async function scoreCorpusGraph(ctx: Context, t: Target, expected: Expected): Promise<void> {
  const prefix = `${t.corpus}/`;
  const rel = (f: string) => (f.startsWith(prefix) ? f.slice(prefix.length) : f);
  const edges = expected.callEdges.filter((e) => e.caller.file.startsWith(prefix));
  const symbols = new SkimSymbols(t.root);
  for (const tool of GRAPH_TOOLS) {
    if (ctx.unavailable.has(tool)) continue;
    const cache = new Map<string, Promise<GraphHit[]>>();
    const ask = (dir: "callers" | "callees", s: Sym) => {
      const sym = { ...s, file: rel(s.file) };
      const key = `${dir} ${sym.file}:${sym.name}`;
      if (!cache.has(key)) cache.set(key, neighbours(ctx, t, tool, dir, sym, symbols));
      return cache.get(key)!;
    };
    const scores = ctx.edgeScores.get(tool) ?? [];
    for (const e of edges) scores.push(scoreEdge(e, { callees: await ask("callees", e.caller), callers: await ask("callers", e.callee) }, expected.lineTolerance, rel));
    ctx.edgeScores.set(tool, scores);
  }
  symbols.close();
}

/** Deterministic sample of non-test functions from skim's index, then each tool's direct call sites of every sample. */
async function sampleRepoGraph(ctx: Context, t: Target): Promise<RepoReport["callgraph"]> {
  const symbols = new SkimSymbols(t.root);
  const rank = (id: string) => createHash("sha1").update(id).digest("hex");
  const sample = symbols
    .functions()
    .filter((f) => !TEST_FILE.test(f.file) && !f.id.includes("<") && f.name.length >= 3)
    .sort((a, b) => rank(a.id).localeCompare(rank(b.id)))
    .slice(0, SAMPLE_SIZE);
  const samples: NonNullable<RepoReport["callgraph"]>["samples"] = [];
  for (const f of sample) {
    const s = { file: f.file, name: f.id.slice(f.id.indexOf("#") + 1), line: f.line };
    const callers = {} as Record<GraphTool, string[] | null>;
    for (const tool of GRAPH_TOOLS) {
      // caller identity is the enclosing function (file + last name segment): tools place a call at different lines (codegraph's synthesized JSX edges carry the function's first line)
      callers[tool] = ctx.unavailable.has(tool) ? null : [...new Set((await neighbours(ctx, t, tool, "callers", s, symbols)).map((h) => `${h.file}:${lastSegment(h.name)}`))].sort();
    }
    samples.push({ symbol: `${s.file}:${s.name}`, callers });
  }
  symbols.close();
  const pairs: NonNullable<RepoReport["callgraph"]>["pairs"] = [];
  for (let i = 0; i < GRAPH_TOOLS.length; i++) {
    for (let j = i + 1; j < GRAPH_TOOLS.length; j++) {
      const a = GRAPH_TOOLS[i]!;
      const b = GRAPH_TOOLS[j]!;
      const js: number[] = [];
      let identical = 0;
      for (const s of samples) {
        const ca = s.callers[a];
        const cb = s.callers[b];
        if (ca === null || cb === null) continue;
        const union = new Set([...ca, ...cb]).size;
        js.push(union === 0 ? 1 : ca.filter((x) => cb.includes(x)).length / union);
        if (ca.join() === cb.join()) identical++;
      }
      pairs.push({ a, b, meanJaccard: js.length === 0 ? null : Math.round((js.reduce((x, y) => x + y, 0) / js.length) * 1000) / 1000, identical, compared: js.length });
    }
  }
  return { samples, pairs };
}

function repoAgreement(ctx: Context, t: Target, tol: number): Pick<RepoReport, "counts" | "agreement"> {
  const mine = ctx.findings.filter((f) => f.target === t.name);
  const counts: RepoReport["counts"] = {};
  for (const f of mine) {
    counts[f.tool] ??= {};
    const key = `${f.category}/${f.rule}`;
    counts[f.tool]![key] = (counts[f.tool]![key] ?? 0) + 1;
  }
  const agreement: RepoReport["agreement"] = [];
  for (const category of AGREEMENT_CATEGORIES) {
    const of = mine.filter((f) => f.category === category);
    const tools = t.analyzers.filter((a) => !ctx.unavailable.has(a) && (category !== "taint" || a === "skim" || a === "semgrep"));
    const rules = [...new Set(of.map((f) => f.rule))].sort();
    for (let i = 0; i < tools.length; i++) {
      for (let j = i + 1; j < tools.length; j++) {
        const a = tools[i]!;
        const b = tools[j]!;
        const shared = rules.filter((r) => inScope(a, r) && inScope(b, r));
        if (shared.length === 0) continue;
        const pick = (tool: string, rule: string | null) => of.filter((f) => f.tool === tool && (rule === null ? shared.includes(f.rule) : f.rule === rule));
        agreement.push({ category, rule: null, a, b, ...jaccard(pick(a, null), pick(b, null), tol) });
        for (const rule of shared) agreement.push({ category, rule, a, b, ...jaccard(pick(a, rule), pick(b, rule), tol) });
      }
    }
  }
  return { counts, agreement };
}

function scoreOwasp(ctx: Context, t: Target, semgrepRaw: string | null): void {
  const csv = join(t.root, "expectedresults-1.2.csv");
  if (!existsSync(csv)) {
    ctx.errors.push({ tool: "bench", target: t.name, phase: "owasp", message: "expectedresults-1.2.csv missing" });
    return;
  }
  const cases = parseOwaspExpected(readFileSync(csv, "utf8"));
  const testOf = (file: string) => /(BenchmarkTest\d+)\.java$/.exec(file)?.[1] ?? null;
  const add = (m: Map<string, Set<number>>, file: string, cwes: number[]) => {
    const test = testOf(file);
    if (test === null) return;
    const s = m.get(test) ?? new Set<number>();
    for (const c of cwes) s.add(c);
    m.set(test, s);
  };
  const rows: NonNullable<Context["owasp"]>["rows"] = [];
  if (semgrepRaw !== null) {
    const m = new Map<string, Set<number>>();
    for (const r of semgrepResults(readFileSync(semgrepRaw, "utf8")).results) {
      const cwe = CWE_BY_TAINT_RULE[semgrepFamily(r) ?? ""];
      if (cwe !== undefined) add(m, r.path, [cwe]);
    }
    rows.push(...owaspScore(cases, m, OWASP_CWES).map((r) => ({ ...r, tool: "semgrep", supported: OWASP_SUPPORT.semgrep!.includes(r.cwe) })));
  }
  const skim = ctx.findings.filter((f) => f.tool === "skim" && f.target === t.name && f.category === "taint");
  if (t.analyzers.includes("skim")) {
    const m = new Map<string, Set<number>>();
    for (const f of skim) {
      const cwe = CWE_BY_TAINT_RULE[f.rule];
      if (cwe !== undefined) add(m, f.file, [cwe]);
    }
    rows.push(...owaspScore(cases, m, OWASP_CWES).map((r) => ({ ...r, tool: "skim", supported: OWASP_SUPPORT.skim!.includes(r.cwe) })));
  }
  ctx.owasp = { rows, cases: cases.length };
}

function corpusReport(ctx: Context, expected: Expected) {
  const corpusFindings = ctx.findings
    .filter((f) => f.target.startsWith("corpus-"))
    .map((f) => {
      const dir = f.target.slice("corpus-".length).replace("-", "/");
      return { ...f, file: `${dir}/${f.file}` };
    });
  const rows: {
    tool: Tool;
    category: string;
    applicable: boolean;
    crossTool: boolean;
    all: Tally | null;
    inScope: Tally | null;
    callees?: Tally | null;
    callers?: Tally | null;
  }[] = [];
  const details: Record<string, Record<string, FindingScore["outcomes"] | EdgeScore[]>> = {};
  const unlisted: Finding[] = [];
  for (const tool of TOOLS) {
    details[tool] = {};
    for (const category of FINDING_CATEGORIES) {
      const analyzer = tool as Analyzer;
      const applicable = analyzer in SCOPE && ctx.ran.has(`${tool}|${category}`) && !ctx.unavailable.has(tool);
      if (!applicable) {
        rows.push({ tool, category, applicable, crossTool: category !== "idempotency", all: null, inScope: null });
        continue;
      }
      const mine = corpusFindings.filter((f) => f.tool === tool && f.file.startsWith(`${category}/`));
      const s = scoreFindings(expected, category, mine, SCOPE[analyzer] ?? null);
      rows.push({ tool, category, applicable, crossTool: category !== "idempotency", all: s.all, inScope: s.inScope });
      details[tool]![category] = s.outcomes;
      unlisted.push(...s.unlisted);
    }
    const edges = ctx.edgeScores.get(tool as GraphTool);
    if (edges === undefined) {
      rows.push({ tool, category: "callgraph", applicable: false, crossTool: true, all: null, inScope: null });
      continue;
    }
    const callees = tallyOutcomes(edges.map((e) => e.callees));
    const callers = tallyOutcomes(edges.map((e) => e.callers));
    const all = tallyOutcomes(edges.flatMap((e) => [e.callees, e.callers]));
    rows.push({ tool, category: "callgraph", applicable: true, crossTool: true, all, inScope: all, callees, callers });
    details[tool]!.callgraph = edges;
  }
  const graphBreakdown: Record<string, Record<string, Tally | null>> = {};
  for (const [tool, edges] of ctx.edgeScores) {
    graphBreakdown[tool] = {};
    for (const key of [...new Set(edges.flatMap((e) => [`language:${e.language}`, `kind:${e.kind}`]))].sort()) {
      const [field, value] = key.split(":") as ["language" | "kind", string];
      graphBreakdown[tool]![key] = tallyOutcomes(edges.filter((e) => e[field] === value).flatMap((e) => [e.callees, e.callers]));
    }
  }
  const taintBreakdown: Record<string, Record<string, Tally>> = {};
  for (const tool of ["skim", "semgrep"] as const) {
    const outcomes = details[tool]?.taint as FindingScore["outcomes"] | undefined;
    if (!outcomes) continue;
    taintBreakdown[tool] = {};
    for (const lang of ["typescript", "python", "go", "java"]) {
      for (const hop of ["same", "cross"]) {
        const ids = new Set(expected.findings.filter((f) => f.category === "taint" && f.language === lang && f.note.startsWith(hop === "same" ? "same-function" : "cross-function")).map((f) => f.id));
        const os = outcomes.filter((o) => ids.has(o.id));
        const n = (x: string) => os.filter((o) => o.outcome === x).length;
        taintBreakdown[tool]![`${lang}/${hop}-function`] = {
          tp: n("TP"),
          fp: n("FP"),
          fn: n("FN"),
          tn: n("TN"),
          precision: null,
          recall: n("TP") + n("FN") === 0 ? null : Math.round((n("TP") / (n("TP") + n("FN"))) * 1000) / 1000,
          f1: null,
        };
      }
    }
  }
  return { rows, details, unlisted, graphBreakdown, taintBreakdown };
}

async function main(): Promise<void> {
  const args = parseArgs(Bun.argv.slice(2));
  const work = args.work;
  const bin: Record<Tool, string> = {
    skim: args.skim,
    semgrep: join(work, "tools/semgrep/bin/semgrep"),
    knip: join(work, "tools/knip/node_modules/.bin/knip"),
    "dependency-cruiser": join(work, "tools/dependency-cruiser/node_modules/.bin/depcruise"),
    codegraph: join(work, "tools/codegraph/node_modules/.bin/codegraph"),
    srcwalk: join(work, "tools/srcwalk/bin/srcwalk"),
  };
  const home = join(work, "home");
  mkdirSync(home, { recursive: true });
  const ctx: Context = {
    work,
    reps: args.reps,
    bin,
    refSkim: args.ref,
    rules: existsSync(bin.semgrep) ? await semgrepRules(work) : { default: "", owasp: "", sha256: {} },
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      TMPDIR: process.env.TMPDIR ?? "/tmp",
      LANG: "en_US.UTF-8",
      HOME: home,
      XDG_CACHE_HOME: join(home, ".cache"),
      NO_COLOR: "1",
      CODEGRAPH_TELEMETRY: "0",
      SEMGREP_SEND_METRICS: "off",
      SEMGREP_ENABLE_VERSION_CHECK: "0",
    },
    results: join(work, "results"),
    perf: [],
    queries: [],
    errors: [],
    findings: [],
    ran: new Set(),
    unavailable: new Set(TOOLS.filter((t) => !existsSync(bin[t]))),
    edgeScores: new Map(),
    repos: {},
    owasp: null,
    parity: [],
  };
  for (const t of ctx.unavailable) ctx.errors.push({ tool: t, target: "-", phase: "install", message: `not installed at ${bin[t]}` });
  const expected = loadExpected();
  const targets = [...corpusTargets(work), ...(args.corpusOnly ? [] : repoTargets(work))].filter((t) => args.only === null || args.only.has(t.name));
  const started = Date.now();
  for (const t of targets) {
    if (!existsSync(t.root) && t.corpus === undefined) {
      ctx.errors.push({ tool: "bench", target: t.name, phase: "clone", message: `missing ${t.root}` });
      continue;
    }
    console.error(`== ${t.name}`);
    prepare(work, t);
    const { semgrepRaw } = await runAnalyzers(ctx, t);
    if (t.callgraph) await indexGraphs(ctx, t);
    if (t.corpus !== undefined && t.callgraph) await scoreCorpusGraph(ctx, t, expected);
    if (t.corpus === undefined) {
      ctx.repos[t.name] = { ...repoAgreement(ctx, t, expected.lineTolerance), callgraph: t.callgraph ? await sampleRepoGraph(ctx, t) : null };
      if (t.owasp) scoreOwasp(ctx, t, semgrepRaw);
    }
  }
  const versions = existsSync(join(work, "versions.json")) ? JSON.parse(readFileSync(join(work, "versions.json"), "utf8")) : null;
  const queryStats = Object.entries(Object.groupBy(ctx.queries, (q) => `${q.tool}|${q.target}`)).map(([key, qs]) => {
    const [tool, target] = key.split("|");
    const rss = qs!.map((q) => q.maxRssBytes).filter((r): r is number => r !== null);
    return { tool, target, count: qs!.length, failed: qs!.filter((q) => !q.ok).length, medianMs: median(qs!.map((q) => q.wallMs)), maxRssBytes: rss.length > 0 ? Math.max(...rss) : null };
  });
  const summary = {
    generatedAt: new Date().toISOString(),
    durationS: Math.round((Date.now() - started) / 1000),
    workDir: basename(work),
    reps: ctx.reps,
    versions,
    semgrepRules: ctx.rules.sha256,
    unavailable: [...ctx.unavailable],
    corpus: corpusReport(ctx, expected),
    performance: ctx.perf,
    queries: queryStats,
    repos: ctx.repos,
    owasp: ctx.owasp,
    skimParity: ctx.parity,
    errors: ctx.errors,
  };
  mkdirSync(dirname(args.summary), { recursive: true });
  writeFileSync(args.summary, `${JSON.stringify(summary, null, 2)}\n`);
  writeFileSync(join(ctx.results, "normalized.json"), `${JSON.stringify(ctx.findings, null, 1)}\n`);
  for (const r of summary.corpus.rows.filter((r) => r.applicable)) {
    const t = r.inScope;
    console.log(`${r.tool.padEnd(19)} ${r.category.padEnd(13)} tp ${t?.tp} fp ${t?.fp} fn ${t?.fn}  P ${t?.precision ?? "-"}  R ${t?.recall ?? "-"}`);
  }
  console.log(`summary: ${args.summary} (${ctx.errors.length} errors recorded)`);
}

await main();
