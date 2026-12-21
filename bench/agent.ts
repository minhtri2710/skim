/**
 * Agent benchmark (g-agent-bench): bun agent.ts run --bin <skim> --label <name> --out <dir> [--reps n]
 *                                  bun agent.ts compare <a.json> <b.json>
 *
 * Replays agent/tasks.json against one skim binary with a scripted agent, not a live model. Each ask starts with the
 * invocation an agent writes from the intent alone; every later call follows only text the previous output printed
 * (a "Did you mean" command, a "pass one of" or "candidates:" list, one "similar:" target), else one lookup
 * (query symbol / skim_discover, or --help for an unknown command). The agent stops at its first successful
 * non-lookup call, when nothing points anywhere, or at the call cap; it never sees the expectation. Its final answer
 * (the last non-lookup output) is then judged by oracle.ts against claims grounded in the fixture sources.
 * Friction (calls, invalid invocations, recovery, tokens) and evidence quality are reported apart; times are reported
 * raw per fixture and never pooled across fixtures or used for repeatability.
 * Each task of each rep runs in a fresh copy of its fixture with its own Git root, HOME and index; edits between asks
 * are applied to that copy, and an MCP task keeps one server for all its asks. The network is not used.
 * The result is <out>/<label>.json and is never overwritten; reps must agree on everything but time.
 */
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { type Ask, type Edit, type Final, type Invocation, type Judgment, type Outcome, type Task, TAGS, askTrees, isAsk, judge, loadSpec, parse, rootOf } from "./oracle.ts";

/** All the agent knows of an ask: the oracle's expectation is not part of it. */
type Prompt = Pick<Ask, "first" | "choose">;

const DIR = join(import.meta.dir, "agent");
/** Enough for two targets that each need a lookup and a retry; past it the ask stops as call-cap. */
const MAX_CALLS = 6;
const CALL_TIMEOUT_MS = 60_000;
const FORMAT = 1;

interface Call {
  invocation: Invocation;
  lookup: boolean;
  exit: number | null;
  invalid: boolean;
  chars: number;
  sha256: string;
  /** The same output was already read earlier in the task. */
  reread: boolean;
  head: string;
  ms: number;
  /** Peak RSS of a CLI call's process; null for MCP (one long-lived server, not measured per call). */
  maxRssBytes: number | null;
}
interface AskSample {
  stop: "answered" | "no-hint" | "call-cap" | "harness-error";
  judgment: Judgment;
  transcript: Call[];
  /** From the ask's first call to its final answer, when it answered. */
  answerMs: number | null;
}
interface Sample {
  rep: number;
  task: string;
  outcome: Outcome;
  calls: number;
  invalid: number;
  recovered: boolean;
  tokens: number;
  /** Tokens of outputs the task had already read once. */
  rereadTokens: number;
  asks: AskSample[];
  harnessError: string | null;
  /** Cold index of this task's main copy: wall ms, peak RSS of the process, and the size of .skim afterwards. */
  index: { ms: number; maxRssBytes: number | null; bytes: number } | null;
}

const sha = (s: string | Buffer) => createHash("sha256").update(s).digest("hex");
const tokens = (chars: number) => Math.ceil(chars / 4);

function editDistance(a: string, b: string): number {
  const d = Array.from({ length: a.length + 1 }, (_, i) => [i, ...Array(b.length).fill(0)]);
  for (let j = 1; j <= b.length; j++) d[0]![j] = j;
  for (let i = 1; i <= a.length; i++)
    for (let j = 1; j <= b.length; j++)
      d[i]![j] = Math.min(d[i - 1]![j]! + 1, d[i]![j - 1]! + 1, d[i - 1]![j - 1]! + (a[i - 1] === b[j - 1] ? 0 : 1));
  return d[a.length]![b.length]!;
}

/** Targets an output lists with the text describing each: "pass one of T (..), ..", "candidates: T, ..", lines "T  [..]". */
export function listed(text: string): { target: string; entry: string }[] {
  const pass = /pass one of (.*)$/m.exec(text);
  if (pass) {
    const parts = pass[1]!.split(/, (?=\S+:\S+ \()/);
    return parts.map((p) => ({ target: p.slice(0, p.indexOf(" (")), entry: p }));
  }
  const cand = /candidates: (.*)$/m.exec(text);
  if (cand) return cand[1]!.split(", ").map((t) => ({ target: t.trim(), entry: t.trim() }));
  return [...text.matchAll(/^(\S+:\S+)  \[(.*)$/gm)].map((m) => ({ target: m[1]!, entry: m[0] }));
}

/** The qualified name a target names, without an overload's @line. */
const qualifiedOf = (t: string) => t.slice(t.indexOf(":") + 1).replace(/@\d+$/, "");

/** The one listed target the intent singles out: its name matches the wanted name, then the choose text decides. */
export function pick(list: { target: string; entry: string }[], wanted: string, choose?: string): string | null {
  const name = wanted.includes(":") ? qualifiedOf(wanted) : wanted.replace(/^\.\//, "");
  let hits = list.filter((l) => {
    const q = qualifiedOf(l.target);
    return q === name || q.endsWith("." + name) || l.target === wanted;
  });
  if (hits.length > 1 && choose !== undefined) hits = hits.filter((l) => l.entry.includes(choose));
  return hits.length === 1 ? hits[0]!.target : null;
}

function env(home: string, ceiling: string): Record<string, string> {
  return {
    PATH: "/usr/bin:/bin",
    HOME: home,
    LANG: "en_US.UTF-8",
    NO_COLOR: "1",
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CEILING_DIRECTORIES: ceiling,
  };
}

class Runner {
  private client: Client | null = null;
  constructor(
    readonly bin: string,
    readonly root: string,
    readonly env: Record<string, string>,
  ) {}

  cli(args: string[]): { exit: number | null; text: string; maxRssBytes: number | null } {
    const p = Bun.spawnSync([this.bin, ...args, "--root", this.root], { cwd: this.root, env: this.env, stdin: "ignore", timeout: CALL_TIMEOUT_MS, killSignal: "SIGKILL" });
    return { exit: p.exitCode, text: p.stdout.toString() + p.stderr.toString(), maxRssBytes: p.resourceUsage?.maxRSS ?? null };
  }

  private async connect(): Promise<Client> {
    if (this.client === null) {
      const transport = new StdioClientTransport({ command: this.bin, args: ["mcp", "--root", this.root], env: this.env, cwd: this.root, stderr: "ignore" });
      this.client = new Client({ name: "skim-agent-bench", version: "0" });
      await this.client.connect(transport);
    }
    return this.client;
  }

  async mcp(tool: string, args: Record<string, unknown>): Promise<{ exit: number | null; text: string }> {
    const client = await this.connect();
    try {
      const r = (await client.callTool({ name: tool, arguments: args }, undefined, { timeout: CALL_TIMEOUT_MS })) as { content: { text: string }[]; isError?: boolean };
      return { exit: r.isError ? 1 : 0, text: r.content.map((c) => c.text).join("\n") };
    } catch (e) {
      // a schema rejection is a protocol error: an invalid invocation the agent reads
      return { exit: 1, text: String(e instanceof Error ? e.message : e) };
    }
  }

  /** What the binary offers: CLI command words from --help, MCP tools and each tool's modes. */
  async capabilities(): Promise<string[]> {
    const help = this.cli(["--help"]).text;
    const caps = new Set([...help.matchAll(/^ {2}([a-z]+)\b/gm)].map((m) => m[1]!));
    const { tools } = await (await this.connect()).listTools();
    for (const t of tools) {
      caps.add(t.name);
      const mode = (t.inputSchema.properties as Record<string, { enum?: string[] }> | undefined)?.mode;
      for (const m of mode?.enum ?? []) caps.add(t.name + ":" + m);
    }
    return [...caps].sort();
  }

  async close(): Promise<void> {
    await this.client?.close();
    this.client = null;
  }
}

/** Every target argument of an invocation, in order: CLI words after the command words, MCP target fields. */
function targets(inv: Invocation): string[] {
  if (!Array.isArray(inv)) return ["target", "to", "targets"].flatMap((k) => (typeof inv.args[k] === "string" ? [inv.args[k] as string] : []));
  return inv.slice(inv[0] === "query" ? 2 : 1).filter((a) => !a.startsWith("-"));
}

/** The invocation with one target argument replaced. */
function replaceTarget(inv: Invocation, from: string, to: string): Invocation {
  if (Array.isArray(inv)) {
    const i = inv.lastIndexOf(from);
    return [...inv.slice(0, i), to, ...inv.slice(i + 1)];
  }
  const key = Object.keys(inv.args).find((k) => inv.args[k] === from)!;
  return { tool: inv.tool, args: { ...inv.args, [key]: to } };
}

/** The target an error is about: the one it quotes, else the first argument. */
function blamed(inv: Invocation, text: string): string {
  const all = targets(inv);
  const quoted = /invalid target "([^"]*)"|"([^"]*)" (?:names|in \S+ names|is not)|no symbol "([^"]*)" in (\S+);/.exec(text);
  if (quoted) {
    const q = quoted[1] ?? quoted[2] ?? (quoted[4] ? quoted[4] + ":" + quoted[3] : quoted[3]);
    const hit = all.find((t) => t === q || t.endsWith(":" + q) || q.endsWith(t));
    if (hit !== undefined) return hit;
  }
  return all[0]!;
}

interface State {
  /** The invocation being repaired (a lookup does not replace it). */
  base: Invocation;
  /** The target of base the last error blamed, and the name looked up for it. */
  wanted: string | null;
  lookedUp: string | null;
}

/** The next invocation the agent makes from what the last output printed, or null when nothing points anywhere. */
function next(ask: Prompt, inv: Invocation, text: string, st: State): Invocation | null {
  const mcp = !Array.isArray(inv);
  if (!mcp) {
    const args = inv as string[];
    const dym = /Did you mean: skim (\S+)/.exec(text);
    if (dym) return (st.base = [dym[1]!, ...args.slice(1)]);
    if (/unknown command: /.test(text)) {
      // no suggestion: the agent picks the closest command name the output lists
      const names = new Set([...text.matchAll(/^  ([a-z]+)\b/gm)].map((m) => m[1]!));
      for (const n of /^Commands: (.*)$/m.exec(text)?.[1]?.split(", ") ?? []) names.add(n);
      const best = [...names].map((n) => [editDistance(args[0]!, n), n] as const).sort((a, b) => a[0] - b[0] || a[1].localeCompare(b[1]))[0];
      return best && best[0] <= 2 ? (st.base = [best[1], ...args.slice(1)]) : null;
    }
  }
  const lookup = st.lookedUp !== null && inv !== st.base;
  const wanted = lookup ? st.wanted! : blamed(inv, text);
  const list = listed(text);
  if (list.length > 0) {
    // a lookup listing one symbol is the answer to that lookup; otherwise the intent must single one out
    const t = lookup && list.length === 1 ? list[0]!.target : pick(list, wanted, ask.choose);
    if (t !== null && t !== wanted) return (st.base = replaceTarget(st.base, wanted, t));
  }
  const similar = /similar: (\S+)$/m.exec(text);
  if (similar) return (st.base = replaceTarget(st.base, wanted, similar[1]!));
  if (st.lookedUp === wanted) return null;
  st.wanted = wanted;
  st.lookedUp = wanted;
  const name = lookupName(wanted);
  return mcp ? { tool: "skim_discover", args: { query: name } } : ["query", "symbol", name];
}

/** The text an agent searches for: the name part of a target, or a path stripped of ./ */
function lookupName(t: string): string {
  if (t.includes(":")) return t.slice(t.indexOf(":") + 1);
  return t.replace(/^\.\//, "");
}

/** The text an agent searches for: the name part of a target, or a path stripped of ./ */
function lookupName(t: string): string {
  if (t.includes(":")) return t.slice(t.indexOf(":") + 1);
  return t.replace(/^\.\//, "");
}

/** "{prev}" in an invocation is the first target the previous ask's final answer lists after its header (external symbols aside). */
export function fill(inv: Invocation, prev: string | null): Invocation | null {
  const s = JSON.stringify(inv);
  if (!s.includes("{prev}")) return inv;
  if (prev === null) return null;
  const t = parse(prev).items.slice(1).flatMap((i) => i.targets).find((x) => !x.startsWith("ext:"));
  return t === undefined ? null : (JSON.parse(s.replaceAll("{prev}", t.replaceAll("\\", "\\\\").replaceAll('"', '\\"'))) as Invocation);
}

/** One ask: the agent's episode, then the judgment of its final answer. Nothing of the expectation reaches next(). */
async function runAsk(r: Runner, ask: Prompt, seen: Set<string>): Promise<{ stop: AskSample["stop"]; transcript: Call[]; first: Final | null; final: Final | null; answerMs: number | null; error: string | null }> {
  const transcript: Call[] = [];
  const t0 = performance.now();
  let inv: Invocation = ask.first;
  const st: State = { base: ask.first, wanted: null, lookedUp: null };
  let final: Final | null = null;
  let first: Final | null = null;
  let stop: AskSample["stop"] = "no-hint";
  while (true) {
    const lookup = inv !== st.base;
    const c0 = performance.now();
    let res: { exit: number | null; text: string; maxRssBytes?: number | null };
    try {
      res = Array.isArray(inv) ? r.cli(inv) : await r.mcp(inv.tool, inv.args);
    } catch (e) {
      return { stop: "harness-error", transcript, first, final, answerMs: null, error: String(e instanceof Error ? e.message : e).slice(0, 300) };
    }
    if (res.exit === null) return { stop: "harness-error", transcript, first, final, answerMs: null, error: "call killed after " + CALL_TIMEOUT_MS + " ms" };
    const invalid = Array.isArray(inv) ? res.exit === 2 : res.exit !== 0;
    const h = sha(res.text);
    transcript.push({ invocation: inv, lookup, exit: res.exit, invalid, chars: res.text.length, sha256: h, reread: seen.has(h), head: res.text.split("\n")[0]!.slice(0, 300), ms: Math.round(performance.now() - c0), maxRssBytes: res.maxRssBytes ?? null });
    seen.add(h);
    // a report ("# " header) that exits 1 or is an MCP error result (no path, findings) is an answer; exit 2 is a usage error
    const answered = res.exit === 0 || (res.exit === 1 && res.text.startsWith("# "));
    if (!lookup) final = { ok: answered, text: res.text };
    first ??= final;
    if (!lookup && answered) return { stop: "answered", transcript, first, final, answerMs: Math.round(performance.now() - t0), error: null };
    if (transcript.length === MAX_CALLS) {
      stop = "call-cap";
      break;
    }
    const n = next(ask, inv, res.text, st);
    if (n === null) break;
    inv = n;
  }
  return { stop, transcript, first, final, answerMs: null, error: null };
}

const SEVERITY: Outcome[] = ["harness-error", "wrong", "unsupported", "no-answer", "missing-evidence", "correct"];

/** The outcome of an ask: no answer from a binary without the capability the ask needs is unsupported; a wrong or partial answer stays what it is. */
export function outcomeOf(j: Judgment, capability: string, caps: ReadonlySet<string>): Outcome {
  return j.outcome === "no-answer" && !caps.has(capability) ? "unsupported" : j.outcome;
}

/** A project file in an ancestor of dir (node_modules, package.json, a Git repository) that skim could resolve from outside the copy, or null. */
export function outsideProject(dir: string): string | null {
  for (let d = dirname(dir); ; d = dirname(d)) {
    for (const n of ["node_modules", "package.json", ".git", "tsconfig.json", "pyproject.toml"]) if (existsSync(join(d, n))) return join(d, n);
    if (dirname(d) === d) return null;
  }
}

function dirBytes(d: string): number {
  if (!existsSync(d)) return 0;
  return readdirSync(d, { recursive: true, withFileTypes: true }).reduce((s, e) => s + (e.isFile() ? statSync(join(e.parentPath, e.name)).size : 0), 0);
}

function git(args: string[], cwd: string, e: Record<string, string>): void {
  const p = Bun.spawnSync(["git", ...args], { cwd, env: e, timeout: CALL_TIMEOUT_MS, killSignal: "SIGKILL" });
  if (p.exitCode !== 0) throw new Error("git " + args.join(" ") + ": " + p.stderr.toString());
}

function applyEdits(root: string, edits: readonly Edit[]): void {
  for (const e of edits) {
    const p = join(root, e.path);
    if ("write" in e) {
      mkdirSync(dirname(p), { recursive: true });
      writeFileSync(p, e.write);
    } else if ("renameTo" in e) {
      mkdirSync(dirname(join(root, e.renameTo)), { recursive: true });
      renameSync(p, join(root, e.renameTo));
    } else rmSync(p);
  }
}

async function runTask(bin: string, task: Task, rep: number, caps: Set<string> | null, trees: ReturnType<typeof askTrees>): Promise<{ sample: Sample; caps: Set<string> }> {
  const work = mkdtempSync(join(tmpdir(), "skim-agent-"));
  const leak = outsideProject(work);
  const asks: AskSample[] = [];
  let harnessError: string | null = null;
  let index: Sample["index"] = null;
  const runners = new Map<string, Runner>();
  const seen = new Set<string>();
  let prevText: string | null = null;
  try {
    if (leak !== null) throw new Error("the task copy would see " + leak + " above it; set TMPDIR outside any project");
    const main = join(work, "repo");
    const home = join(work, "home");
    mkdirSync(home);
    cpSync(resolve(DIR, task.fixture), main, { recursive: true });
    writeFileSync(join(main, ".gitignore"), ".skim/\n");
    const e = env(home, work);
    for (const g of [["init", "-q"], ["add", "-A"], ["-c", "user.name=bench", "-c", "user.email=bench@invalid", "commit", "-qm", "fixture"]]) git(g, main, e);
    const open = (name: string, root: string) => {
      const r = new Runner(bin, root, e);
      const i0 = performance.now();
      const idx = r.cli(["index"]);
      const ms = Math.round(performance.now() - i0);
      if (idx.exit !== 0) throw new Error("index failed in " + name + ": " + idx.text.slice(0, 300));
      runners.set(name, r);
      return { ms, maxRssBytes: idx.maxRssBytes, bytes: dirBytes(join(root, ".skim")) };
    };
    index = open("main", main);
    caps ??= new Set(await runners.get("main")!.capabilities());
    let i = 0;
    for (const turn of task.turns) {
      if ("worktree" in turn) {
        const root = join(work, "wt-" + turn.worktree);
        git(["worktree", "add", "-q", "--detach", root], main, e);
        open(turn.worktree, root);
        continue;
      }
      const r = runners.get(rootOf(turn))!;
      if (!isAsk(turn)) {
        applyEdits(r.root, turn.edit);
        continue;
      }
      const tree = trees[i++]!;
      const first = fill(turn.first, prevText);
      const a = first === null ? { stop: "no-hint" as const, transcript: [], first: null, final: null, answerMs: null, error: null } : await runAsk(r, { first, choose: turn.choose }, seen);
      prevText = a.final?.ok ? a.final.text : null;
      if (a.error !== null) {
        harnessError = a.error;
        break;
      }
      // an expected error is the tool's response to the input as given; a recovery to another target answers another question
      const j = judge(turn.expect, "error" in turn.expect ? a.first : a.final, tree);
      asks.push({ stop: a.stop, judgment: { ...j, outcome: outcomeOf(j, turn.capability, caps) }, transcript: a.transcript, answerMs: a.answerMs });
    }
  } catch (e) {
    harnessError = String(e instanceof Error ? e.message : e).slice(0, 500);
  } finally {
    for (const r of runners.values()) await r.close().catch(() => undefined);
    rmSync(work, { recursive: true, force: true });
  }
  const all = asks.flatMap((a) => a.transcript);
  const outcome: Outcome = harnessError !== null ? "harness-error" : SEVERITY.find((o) => asks.some((a) => a.judgment.outcome === o))!;
  return {
    caps: caps ?? new Set(),
    sample: {
      rep,
      task: task.id,
      outcome,
      calls: all.length,
      invalid: all.filter((c) => c.invalid).length,
      recovered: outcome === "correct" && asks.some((a) => a.transcript.length > 1),
      tokens: all.reduce((s, c) => s + tokens(c.chars), 0),
      rereadTokens: all.reduce((s, c) => s + (c.reread ? tokens(c.chars) : 0), 0),
      asks,
      harnessError,
      index,
    },
  };
}

/** A sample without its times: what every rep must reproduce exactly. */
const timeless = (s: Sample) => JSON.stringify({ ...s, rep: 0, index: null, asks: s.asks.map((a) => ({ ...a, answerMs: null, transcript: a.transcript.map((c) => ({ ...c, ms: 0, maxRssBytes: null })) })) });

const median = (v: number[]) => (v.length === 0 ? null : [...v].sort((a, b) => a - b)[Math.floor((v.length - 1) / 2)]!);
const ratio = (a: number, b: number) => (b === 0 ? null : Math.round((a / b) * 1000) / 1000);

interface Group {
  tasks: number;
  outcomes: Record<Outcome, number>;
  firstTry: number;
  recovered: number;
  calls: number;
  invalid: number;
  tokens: number;
  rereadTokens: number;
  /** Required claims matched over required claims of every ask, unanswered ones included. */
  evidenceRecall: number | null;
  /** The same for counterevidence claims (something is absent or does not happen). */
  counterRecall: number | null;
  /** Items of closed sections a required claim accounts for, over all items of closed sections. */
  closedPrecision: number | null;
  /** Output items that make a claim a task forbids, and items of closed sections no required claim accounts for. */
  forbiddenClaims: number;
  unsupportedItems: number;
  invalidCitations: number;
  citations: number;
}

function group(ss: Sample[]): Group {
  const outcomes = Object.fromEntries(SEVERITY.map((o) => [o, ss.filter((s) => s.outcome === o).length])) as Record<Outcome, number>;
  const js = ss.flatMap((s) => s.asks.map((a) => a.judgment));
  const closed = js.reduce((a, j) => a + j.closedItems, 0);
  return {
    tasks: ss.length,
    outcomes,
    firstTry: ss.filter((s) => s.outcome === "correct" && s.asks.every((a) => a.transcript.length === 1)).length,
    recovered: ss.filter((s) => s.recovered).length,
    calls: ss.reduce((a, s) => a + s.calls, 0),
    invalid: ss.reduce((a, s) => a + s.invalid, 0),
    tokens: ss.reduce((a, s) => a + s.tokens, 0),
    rereadTokens: ss.reduce((a, s) => a + s.rereadTokens, 0),
    evidenceRecall: ratio(js.reduce((a, j) => a + j.matched, 0), js.reduce((a, j) => a + j.required, 0)),
    counterRecall: ratio(js.reduce((a, j) => a + j.counterMatched, 0), js.reduce((a, j) => a + j.counterRequired, 0)),
    closedPrecision: closed === 0 ? null : ratio(closed - js.reduce((a, j) => a + j.extras, 0), closed),
    forbiddenClaims: js.reduce((a, j) => a + j.forbiddenHits, 0),
    unsupportedItems: js.reduce((a, j) => a + j.extras, 0),
    invalidCitations: js.reduce((a, j) => a + j.invalidCitations, 0),
    citations: js.reduce((a, j) => a + j.citations, 0),
  };
}

async function run(argv: string[]): Promise<void> {
  const flag = (name: string) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);
  const bin = flag("--bin");
  const label = flag("--label");
  const out = flag("--out");
  const reps = Number(flag("--reps") ?? 3);
  const split = flag("--split") ?? "all";
  if (bin === undefined || label === undefined || out === undefined || !/^[\w.-]+$/.test(label) || !(reps >= 1) || !["all", "tuning", "holdout"].includes(split)) {
    console.error("usage: bun agent.ts run --bin <skim> --label <name> --out <dir> [--reps n] [--split all|tuning|holdout]");
    process.exit(2);
  }
  const file = join(out, label + ".json");
  if (existsSync(file)) {
    console.error("refusing to overwrite " + file);
    process.exit(2);
  }
  const tasksText = readFileSync(join(DIR, "tasks.json"), "utf8");
  const { spec, trees } = loadSpec(DIR, tasksText);
  const selected = spec.tasks.filter((t) => split === "all" || t.split === split);
  const fixtures = [...new Set(selected.map((t) => t.fixture))].sort();
  const samples: Sample[] = [];
  let caps: Set<string> | null = null;
  for (let rep = 1; rep <= reps; rep++)
    for (const t of selected) {
      const r = await runTask(resolve(bin), t, rep, caps, askTrees(t, trees.get(t.fixture)!));
      if (r.caps.size > 0) caps = r.caps;
      samples.push(r.sample);
    }
  const byTask = new Map<string, Sample[]>();
  for (const s of samples) byTask.set(s.task, [...(byTask.get(s.task) ?? []), s]);
  const unstable = [...byTask].filter(([, ss]) => new Set(ss.map(timeless)).size > 1).map(([t]) => t);
  const harnessErrors = samples.filter((s) => s.harnessError !== null).map((s) => ({ rep: s.rep, task: s.task, error: s.harnessError }));
  const first = samples.filter((s) => s.rep === 1);
  const meta = new Map(spec.tasks.map((t) => [t.id, t]));
  const result = {
    format: FORMAT,
    label,
    bin: { path: bin, sha256: existsSync(bin) ? sha(readFileSync(bin)) : null },
    fixtureSha256: Object.fromEntries(fixtures.map((f) => [f, sha([...trees.get(f)!].map(([p, l]) => p + "\0" + sha(l.join("\n"))).join("\n"))])),
    tasksSha256: sha(tasksText),
    oracleSha256: sha(readFileSync(join(import.meta.dir, "oracle.ts"))),
    agentSha256: sha(readFileSync(import.meta.path)),
    split,
    reps,
    config: { maxCalls: MAX_CALLS, callTimeoutMs: CALL_TIMEOUT_MS, bun: Bun.version, platform: process.platform + "-" + process.arch, tmp: tmpdir() },
    capabilities: caps === null ? null : [...caps],
    repeatable: unstable.length === 0 && harnessErrors.length === 0,
    unstable,
    harnessErrors,
    summary: {
      all: group(first),
      byCohort: { original: group(first.filter((s) => meta.get(s.task)!.cohort === "original")) },
      bySplit: Object.fromEntries(["tuning", "holdout"].map((sp) => [sp, group(first.filter((s) => meta.get(s.task)!.split === sp))])),
      byTag: Object.fromEntries(TAGS.map((tag) => [tag, Object.fromEntries(["tuning", "holdout"].map((sp) => [sp, group(first.filter((s) => meta.get(s.task)!.split === sp && meta.get(s.task)!.tags.includes(tag)))]))])),
    },
    timing: {
      note: "wall ms and peak RSS on one machine; per fixture, never pooled; not part of repeatability. MCP calls have no per-call RSS (one long-lived server).",
      indexByFixture: Object.fromEntries(fixtures.map((f) => [f, samples.filter((s) => meta.get(s.task)!.fixture === f && s.index !== null).map((s) => s.index!)])),
      /** Median over reps of the time to the first correct final answer of each ask; null when the ask was never correct. */
      firstCorrectMsMedianByTask: Object.fromEntries([...byTask].map(([t, ss]) => [t, median(ss.flatMap((s) => s.asks.flatMap((a) => (a.answerMs !== null && a.judgment.outcome === "correct" ? [a.answerMs] : []))))])),
      cliMaxRssBytesMax: Math.max(0, ...samples.flatMap((s) => s.asks.flatMap((a) => a.transcript.flatMap((c) => (c.maxRssBytes === null ? [] : [c.maxRssBytes]))))),
    },
    samples,
  };
  mkdirSync(out, { recursive: true });
  writeFileSync(file, JSON.stringify(result, null, 2) + "\n", { flag: "wx" });
  console.log(JSON.stringify({ file, repeatable: result.repeatable, harnessErrors: harnessErrors.length, unstable, all: result.summary.all }));
  if (harnessErrors.length > 0) process.exit(1);
}

export type Result = {
  format: number;
  label: string;
  split: string;
  reps: number;
  tasksSha256: string;
  oracleSha256: string;
  agentSha256: string;
  fixtureSha256: Record<string, string>;
  config: { maxCalls: number; callTimeoutMs: number; bun: string; platform: string; tmp: string };
  repeatable: boolean;
  unstable: string[];
  harnessErrors: { task: string }[];
  samples: Sample[];
  summary: { all: Group };
};

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === "string" && v.length > 0;
const isCount = (v: unknown): v is number => Number.isInteger(v) && (v as number) >= 0;

/** One run's result checked against the current contract: its shape, a sample for every task of every rep exactly once, and a clean run. Throws what is wrong. */
export function check(raw: unknown, name: string): Result {
  const bad = (why: string): never => {
    throw new Error(name + ": " + why);
  };
  if (!isObj(raw)) return bad("not a result object");
  if (raw.format !== FORMAT) return bad("format " + String(raw.format) + ", expected " + FORMAT);
  for (const k of ["label", "tasksSha256", "oracleSha256", "agentSha256"]) if (!isStr(raw[k])) bad("missing " + k);
  if (!["all", "tuning", "holdout"].includes(raw.split as string)) bad("bad split");
  if (!isCount(raw.reps) || raw.reps < 1) return bad("bad reps");
  const reps = raw.reps;
  const { fixtureSha256: fx, config: cf, samples, summary } = raw;
  if (!isObj(fx) || Object.keys(fx).length === 0 || !Object.values(fx).every(isStr)) bad("bad fixtureSha256");
  if (!isObj(cf) || !isCount(cf.maxCalls) || !isCount(cf.callTimeoutMs) || !isStr(cf.bun) || !isStr(cf.platform) || !isStr(cf.tmp)) bad("bad config");
  if (!Array.isArray(samples) || samples.length === 0) return bad("no samples");
  if (!isObj(summary) || !isObj(summary.all) || !isCount(summary.all.tasks)) return bad("bad summary");
  if (typeof raw.repeatable !== "boolean" || !Array.isArray(raw.unstable) || !Array.isArray(raw.harnessErrors)) bad("bad repeatability fields");
  const outcomes: string[] = SEVERITY;
  const seen = new Set<string>();
  const tasks = new Set<string>();
  for (const [i, u] of samples.entries()) {
    if (!isObj(u) || !isStr(u.task) || !isCount(u.rep) || !outcomes.includes(u.outcome as string) || !Array.isArray(u.asks) || u.asks.length === 0) return bad("malformed sample " + i);
    if (!isCount(u.calls) || !isCount(u.invalid) || !isCount(u.tokens) || typeof u.recovered !== "boolean" || !(u.harnessError === null || typeof u.harnessError === "string")) bad("malformed sample " + i + " (" + u.task + ")");
    for (const a of u.asks as unknown[]) if (!isObj(a) || !Array.isArray(a.transcript) || !isObj(a.judgment) || !outcomes.includes(a.judgment.outcome as string)) bad("malformed ask in sample " + i + " (" + u.task + ")");
    if (u.rep < 1 || u.rep > reps) bad("sample " + u.task + " has rep " + u.rep + " outside 1.." + reps);
    const key = u.task + "#" + u.rep;
    if (seen.has(key)) bad("duplicate sample " + key);
    seen.add(key);
    tasks.add(u.task);
  }
  for (const t of tasks) for (let r = 1; r <= reps; r++) if (!seen.has(t + "#" + r)) bad("missing sample " + t + "#" + r + " (incomplete run)");
  if (summary.all.tasks !== tasks.size) bad("summary counts " + summary.all.tasks + " tasks, samples have " + tasks.size);
  const r = raw as unknown as Result;
  if (r.harnessErrors.length > 0 || r.samples.some((s) => s.harnessError !== null)) bad("harness errors, not a valid benchmark run");
  if (!r.repeatable || r.unstable.length > 0) bad("not repeatable (unstable: " + r.unstable.join(", ") + ")");
  return r;
}

/** The rep-1 samples of two checked runs paired by task; throws when the runs differ in anything but binary, time and temp directory: split, reps, tasks, oracle, runner, fixtures, configuration or task set. */
export function pairs(x: Result, y: Result): { task: string; a: Sample; b: Sample }[] {
  const same: [string, unknown, unknown][] = [
    ["split", x.split, y.split],
    ["reps", x.reps, y.reps],
    ["tasks", x.tasksSha256, y.tasksSha256],
    ["oracle", x.oracleSha256, y.oracleSha256],
    ["runner (agent.ts)", x.agentSha256, y.agentSha256],
    ["fixtures", x.fixtureSha256, y.fixtureSha256],
    ["configuration", { ...x.config, tmp: null }, { ...y.config, tmp: null }],
  ];
  const diff = same.filter(([, p, q]) => JSON.stringify(p) !== JSON.stringify(q)).map(([n]) => n);
  if (diff.length > 0) throw new Error("not comparable, different " + diff.join(", "));
  const first = (r: Result) => new Map(r.samples.filter((s) => s.rep === 1).map((s) => [s.task, s]));
  const [fx, fy] = [first(x), first(y)];
  const only = [...fx.keys()].filter((t) => !fy.has(t)).concat([...fy.keys()].filter((t) => !fx.has(t)));
  if (only.length > 0) throw new Error("not comparable, tasks in only one run: " + only.join(", "));
  return [...fx].map(([task, a]) => ({ task, a, b: fy.get(task)! }));
}

function compare(a: string, b: string): void {
  let x: Result;
  let y: Result;
  let ps: ReturnType<typeof pairs>;
  try {
    [x, y] = [a, b].map((f) => check(JSON.parse(readFileSync(f, "utf8")), f)) as [Result, Result];
    ps = pairs(x, y);
  } catch (e) {
    console.error((e as Error).message);
    process.exit(2);
  }
  const row = (s: Sample) => s.outcome + " calls " + s.calls + " invalid " + s.invalid + " tokens " + s.tokens;
  console.log("task\t" + x.label + "\t" + y.label);
  for (const p of ps) console.log(p.task + "\t" + row(p.a) + "\t" + row(p.b));
  console.log("all\t" + JSON.stringify(group(ps.map((p) => p.a))) + "\t" + JSON.stringify(group(ps.map((p) => p.b))));
}

if (import.meta.main) {
  const [cmd, ...rest] = process.argv.slice(2);
  if (cmd === "run") await run(rest);
  else if (cmd === "compare" && rest.length === 2) compare(rest[0]!, rest[1]!);
  else {
    console.error("usage: bun agent.ts run --bin <skim> --label <name> --out <dir> [--reps n] | compare <a.json> <b.json>");
    process.exit(2);
  }
}
