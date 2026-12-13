#!/usr/bin/env bun
import { writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import pkg from "../package.json" with { type: "json" };
import { EXIT_CODES } from "./blast/blast.ts";
import { serveStdio } from "./mcp/server.ts";
import { compare } from "./nav/compare.ts";
import { deps } from "./nav/deps.ts";
import { discover, type DiscoverIn } from "./nav/discover.ts";
import { DEFAULT_MAP_BUDGET, repoMap } from "./nav/map.ts";
import { outline } from "./nav/outline.ts";
import { overview } from "./nav/overview.ts";
import { show } from "./nav/show.ts";
import { REF_FILTERS, refs, type RefFilter } from "./refs/refs.ts";
import { audit, blast, callPath, check, context, explore, EXPLORE_BUDGET, EXPLORE_DEPTHS, guide, indexPacket, neighbors, openErrors, Session, slice, symbolSearch, triage, type ExploreDepth, type SliceMode } from "./ops.ts";
import { GRAPH_LEVELS, graphPacket, renderGraph, type GraphLevel } from "./graph/graph.ts";
import { renderMarkdown } from "./output/markdown.ts";
import { envelope, renderText, type Packet } from "./output/packet.ts";
import { ci } from "./review/ci.ts";
import { changeExitCode, review, type ReviewMode } from "./review/review.ts";
import { toSarif } from "./rules/sarif.ts";
import { DEFAULT_DEPTH } from "./slice/slice.ts";
import { TargetError } from "./slice/target.ts";
import { open, SKIM_DIR } from "./store/db.ts";
import { applyChanges, BACKUP_SUFFIX, describeChanges, planChanges, serverCommand } from "./install/install.ts";
import { TARGETS, type Target } from "./install/targets.ts";
import { reportData } from "./report/data.ts";
import { renderReport } from "./report/render.ts";
import { DEFAULT_INTERVAL_MS, MIN_INTERVAL_MS, startWatch } from "./watch.ts";

interface GlobalOptions {
  root: string;
  json: boolean;
}

interface ParsedArgs {
  command: string | undefined;
  positionals: string[];
  flags: Map<string, string | true>;
  global: GlobalOptions;
}

const COMMANDS = ["index", "explore", "query", "slice", "context", "refs", "outline", "show", "discover", "deps", "overview", "map", "compare", "graph", "blast", "review", "check", "triage", "audit", "ci", "report", "watch", "mcp", "install", "uninstall", "guide"] as const;
type Command = (typeof COMMANDS)[number];

const USAGE = `Usage: skim <command> [options]

Commands:
  index [path]                                   Index the project into .skim/skim.db
  explore [query] [--scope path] [--depth brief|deep] [--budget n]
                                                 Start here: no query: a brief of the repo, a directory (overview and
                                                 repo map) or a file (outline, deps, exported symbols by callers);
                                                 a target or unique symbol name: its context (deep adds refs and
                                                 deps); other text: matches with the best ones' callers, callees and
                                                 effects; fits the budget (default ${EXPLORE_BUDGET.brief} brief, ${EXPLORE_BUDGET.deep} deep)
  query callers|callees <target> [--depth n]     Transitive callers or callees
  query symbol <text> [--limit n]                Find symbols by name or path
  query path <from-target> <to-target>           Shortest call path
  slice <target> [--forward|--backward|--intra] [--effects] [--depth n]
                                                 forward: call paths to side effects (--effects adds statement slices)
                                                 backward: callers up to entry points
                                                 intra: statement slice of the calls on a <relpath>:<line> target
  context <target>                               Source, callers, callees, effects and flow map of a target
  refs <target> [--kind call|read|write|type|import|all]
                                                 Every reference to a symbol, grouped by file: calls (also through the
                                                 interface members it implements), reads, writes, type names, imports
  outline <file>                                 Symbols of code; headings of markdown; keys of yaml/json (depth 2);
                                                 the first lines of other text
  show <target>[,<target>...]                    Numbered lines of files, ranges (f:3-9,20-25), symbols (f:name),
                                                 markdown sections (f.md:Heading) and yaml/json keys (f.yaml:a.b)
  discover <query> [--in code|comments|strings|all] [--regex] [--scope path]
                                                 Symbols by name, then file paths, then text in workspace files
  deps <file>                                    Imports, external modules and dependents of a file (any language)
  overview [--scope path]                        Languages, directories, entry points, most-imported modules and
                                                 side effects per project
  map [--focus target,...] [--budget n]          Files ranked by PageRank over references (toward the focus, else the
                                                 working-tree changes) with their top symbols' signatures, filled
                                                 in rank order up to the budget (default ${DEFAULT_MAP_BUDGET} tokens)
  compare <target-a> <target-b>                  Signature, size, callers, callees and effects side by side
  graph [--level symbol|module|project] [--format dot|mermaid|json] [--focus target] [--depth n]
                                                 Dependency graph (default: module level as a mermaid packet);
                                                 dot and mermaid print the bare diagram; --focus keeps nodes within
                                                 --depth hops (default 2) of a symbol, file or project
  blast [--base <ref>] [--head <ref>] [--format text|json|markdown]
                                                 Blast radius of a change (exit 0 SAFE, 1 WATCH, 2 BREAKING, 3 failure)
                                                 base: merge-base with origin/main, else main, else HEAD~1
                                                 head: the working tree unless given
  review [--staged|--all] [--format text|json|markdown]
                                                 Changed symbols, untracked-file outlines, blast radius and findings
                                                 introduced or resolved; default: working tree (staged, unstaged and
                                                 untracked) against HEAD; --staged: the git index against HEAD;
                                                 --all: the working tree against the blast base (exit as blast, at
                                                 least 1 with an introduced error finding; 3 failure)
  check [--format text|json|markdown|sarif] [--rule id] [--hide-rejected] [--new-since <ref>] [--all]
        [--owner <owner>] [--min-risk n]         Run every rule; open findings sorted by risk (0-100), each with its
                                                 owner (CODEOWNERS, else git blame); --all adds triaged findings; exit
                                                 0 no open error finding, 1 open error findings, 3 failure;
                                                 --new-since reports only findings absent at <ref>; with
                                                 decision.enabled in .skim-rules.yaml a decision model judges each
                                                 finding (key: env SKIM_DECISION_API_KEY)
  triage <id-prefix> <status> [--note text] [--by name]
                                                 Record a decision on a finding in .skim-triage.yaml (commit it);
                                                 status: false-positive, accepted-risk, wont-fix, fixed, or open to
                                                 remove the entry
  audit [--refresh]                              Known vulnerabilities of locked packages (package-lock, bun.lock, yarn,
                                                 pnpm, requirements.txt, poetry, go.sum, Cargo, Gemfile) from OSV, with
                                                 reachability; uses the network (SKIM_OSV_URL overrides the endpoint);
                                                 results are cached in .skim/osv and check reports them offline
                                                 (exit 0 none, 1 high or critical, 3 failure)
  ci [--base <ref>] [--sarif <path>] [--format text|markdown]
                                                 blast + check --new-since <base>: writes SARIF of the new findings,
                                                 appends a markdown summary to $GITHUB_STEP_SUMMARY when set, exits
                                                 with the larger of the blast and check codes (3 failure)
  report [--out <path>] [--base <ref>]           One self-contained HTML page (no network): workspace summary, service
                                                 graph, module graph with a focus filter, findings by risk with filters,
                                                 entry points with their effects, and the blast radius against --base;
                                                 written to --out (relative to cwd) or <root>/.skim/report.html
  watch [--interval ms]                          Keep the index current: polls file sizes and mtimes every interval
                                                 (default ${DEFAULT_INTERVAL_MS}, min ${MIN_INTERVAL_MS}) and reindexes incrementally; logs to stderr
  mcp [--watch] [--interval ms]                  Run the stdio MCP server; --watch also keeps the index current
  install [--target t[,t...]] [--global] [--dry-run]
                                                 Register the skim MCP server with coding agents (${TARGETS.join(", ")});
                                                 default: the agents whose project or global config directory exists,
                                                 else claude-code; project files unless --global; adds a usage line
                                                 to an existing AGENTS.md/CLAUDE.md; backs up edited files to
                                                 <file>${BACKUP_SUFFIX}; files with comments are refused with a snippet
  uninstall [--target t[,t...]] [--global] [--dry-run]
                                                 Remove exactly what install added
  guide                                          Print the agent usage guide

Targets: <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>

Global options:
  --root <dir>   Project root (default: cwd)
  --json         JSON output: { title, confidence, caveats, next, data }
  --budget <n>   Compact text output to about n tokens (chars/4)
`;

class UsageError extends Error {}

function intFlag(args: ParsedArgs, name: string, fallback: number): number {
  const v = args.flags.get(name);
  if (v === undefined) return fallback;
  const n = typeof v === "string" && /^\d+$/.test(v) ? Number(v) : NaN;
  if (!Number.isSafeInteger(n) || n < 1) throw new UsageError(`--${name} must be a positive integer`);
  return n;
}

function parseArgs(argv: string[], cwd: string): ParsedArgs {
  const positionals: string[] = [];
  const flags = new Map<string, string | true>();
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (!arg.startsWith("--")) {
      positionals.push(arg);
      continue;
    }
    const eq = arg.indexOf("=");
    if (eq !== -1) {
      flags.set(arg.slice(2, eq), arg.slice(eq + 1));
      continue;
    }
    const name = arg.slice(2);
    const next = argv[i + 1];
    if (VALUE_FLAGS.has(name)) {
      if (next === undefined || next.startsWith("--")) throw new UsageError(`--${name} requires a value`);
      flags.set(name, next);
      i++;
    } else {
      flags.set(name, true);
    }
  }
  const rootFlag = flags.get("root");
  const command = positionals.shift();
  return {
    command,
    positionals,
    flags,
    global: { root: resolve(cwd, typeof rootFlag === "string" ? rootFlag : "."), json: flags.has("json") },
  };
}

const VALUE_FLAGS = new Set(["root", "base", "head", "format", "rule", "limit", "depth", "budget", "in", "scope", "new-since", "sarif", "level", "focus", "owner", "min-risk", "note", "by", "interval", "target", "out", "kind"]);
const DISCOVER_IN: readonly DiscoverIn[] = ["code", "comments", "strings", "all"];

function isCommand(name: string): name is Command {
  return (COMMANDS as readonly string[]).includes(name);
}

async function run(args: ParsedArgs): Promise<number> {
  const { command } = args;
  if (command === undefined || args.flags.has("help")) {
    process.stdout.write(USAGE);
    return command === undefined && !args.flags.has("help") ? 2 : 0;
  }
  if (!isCommand(command)) throw new UsageError(`unknown command: ${command}`);
  switch (command) {
    case "index":
      return runIndex(args);
    case "guide":
      noArgs(args, 0);
      return emit(args, guide());
    case "mcp":
      noArgs(args, 0);
      if (args.flags.has("interval") && !args.flags.has("watch")) throw new UsageError("--interval needs --watch");
      await serveStdio(args.global.root, args.flags.has("watch") ? intervalFlag(args) : undefined);
      return 0;
    case "watch":
      noArgs(args, 0);
      return runWatch(args);
    case "install":
    case "uninstall":
      noArgs(args, 0);
      return runInstall(args, command === "install");
    default:
      return withSession(args, (session) => runRead(command, args, session));
  }
}

function noArgs(args: ParsedArgs, max: number): void {
  if (args.positionals.length > max) throw new UsageError(`${args.command} takes ${max === 0 ? "no arguments" : `at most ${max} argument(s)`}`);
}

function stringFlag(args: ParsedArgs, name: string): string | undefined {
  const v = args.flags.get(name);
  if (v === true) throw new UsageError(`--${name} requires a value`);
  return v;
}

type Format = "text" | "json" | "markdown" | "sarif";

/** --format, defaulting to json with --json and text otherwise; commands list the formats they support. */
function formatFlag(args: ParsedArgs, allowed: readonly Format[]): Format {
  const format = stringFlag(args, "format") ?? (args.global.json ? "json" : "text");
  if (!(allowed as readonly string[]).includes(format)) throw new UsageError(`--format must be ${allowed.join(", ")}`);
  return format as Format;
}

function emit(args: ParsedArgs, packet: Packet, code = 0, format: Format = args.global.json ? "json" : "text", fallbackBudget?: number): number {
  const budget = args.flags.has("budget") ? intFlag(args, "budget", 1) : fallbackBudget;
  if (format === "json") process.stdout.write(`${JSON.stringify(envelope(packet, "cli"), null, 2)}\n`);
  else if (format === "markdown") process.stdout.write(renderMarkdown(packet));
  else process.stdout.write(`${renderText(packet, "cli", budget)}\n`);
  return code;
}

/** Read commands index incrementally first, so they never answer from stale facts. */
async function withSession(args: ParsedArgs, fn: (session: Session) => number | Promise<number>): Promise<number> {
  const store = open(args.global.root);
  try {
    const session = new Session(args.global.root, store);
    await session.refresh();
    return await fn(session);
  } finally {
    store.close();
  }
}

function one(args: ParsedArgs, what: string): string {
  const [first, ...rest] = args.positionals;
  if (first === undefined || rest.length > 0) throw new UsageError(`${args.command} takes exactly one ${what}`);
  return first;
}

function intervalFlag(args: ParsedArgs): number {
  const ms = intFlag(args, "interval", DEFAULT_INTERVAL_MS);
  if (ms < MIN_INTERVAL_MS) throw new UsageError(`--interval must be at least ${MIN_INTERVAL_MS} ms`);
  return ms;
}

/** Watches until SIGINT, SIGTERM or the end of stdin. */
async function runWatch(args: ParsedArgs): Promise<number> {
  const interval = intervalFlag(args);
  const store = open(args.global.root);
  const log = (line: string) => process.stderr.write(`skim watch: ${line}\n`);
  try {
    const watcher = startWatch(new Session(args.global.root, store), interval, log);
    log(`watching ${args.global.root} every ${interval} ms`);
    await new Promise<void>((resolve) => {
      process.once("SIGINT", resolve);
      process.once("SIGTERM", resolve);
      process.stdin.once("end", resolve);
      process.stdin.resume();
    });
    process.stdin.pause();
    await watcher.stop();
    log("stopped");
    return 0;
  } finally {
    store.close();
  }
}

function runInstall(args: ParsedArgs, install: boolean): number {
  const raw = stringFlag(args, "target");
  const targets = raw === undefined ? [] : raw.split(",").map((t) => t.trim());
  for (const t of targets) if (!(TARGETS as readonly string[]).includes(t)) throw new UsageError(`--target must be one or more of ${TARGETS.join(", ")}`);
  const changes = planChanges({ root: args.global.root, targets: targets as Target[], global: args.flags.has("global"), command: serverCommand(args.global.root) }, install);
  const dryRun = args.flags.has("dry-run");
  if (!dryRun) applyChanges(changes);
  process.stdout.write(describeChanges(changes, dryRun));
  return changes.some((c) => c.action === "refused") ? 1 : 0;
}

function runRead(command: Exclude<(typeof COMMANDS)[number], "index" | "guide" | "mcp" | "watch" | "install" | "uninstall">, args: ParsedArgs, session: Session): number | Promise<number> {
  switch (command) {
    case "explore": {
      noArgs(args, 1);
      const depth = stringFlag(args, "depth") ?? "brief";
      if (!(EXPLORE_DEPTHS as readonly string[]).includes(depth)) throw new UsageError(`--depth must be ${EXPLORE_DEPTHS.join(" or ")}`);
      const budget = args.flags.has("budget") ? intFlag(args, "budget", 1) : EXPLORE_BUDGET[depth as ExploreDepth];
      return explore(session, { query: args.positionals[0], scope: stringFlag(args, "scope") ?? "", depth: depth as ExploreDepth, budget }).then((p) => emit(args, p, 0, undefined, budget));
    }
    case "outline":
      return emit(args, outline(session, one(args, "file")));
    case "show":
      if (args.positionals.length === 0) throw new UsageError("show takes one or more targets");
      return emit(args, show(session, args.positionals.join(",")));
    case "discover": {
      const where = stringFlag(args, "in") ?? "all";
      if (!(DISCOVER_IN as readonly string[]).includes(where)) throw new UsageError(`--in must be one of ${DISCOVER_IN.join(", ")}`);
      return discover(session, one(args, "query"), { in: where as DiscoverIn, regex: args.flags.has("regex"), scope: stringFlag(args, "scope") ?? "" }).then((p) =>
        emit(args, p, p.data.symbols.length + p.data.files.length + p.data.text.length > 0 ? 0 : 1),
      );
    }
    case "deps":
      return emit(args, deps(session, one(args, "file")));
    case "overview":
      noArgs(args, 0);
      return emit(args, overview(session, stringFlag(args, "scope") ?? ""));
    case "map":
      noArgs(args, 0);
      return emit(args, repoMap(session, stringFlag(args, "focus"), intFlag(args, "budget", DEFAULT_MAP_BUDGET)));
    case "graph": {
      noArgs(args, 0);
      const level = stringFlag(args, "level") ?? "module";
      if (!(GRAPH_LEVELS as readonly string[]).includes(level)) throw new UsageError(`--level must be ${GRAPH_LEVELS.join(", ")}`);
      const format = stringFlag(args, "format");
      if (format !== undefined && format !== "dot" && format !== "mermaid" && format !== "json") throw new UsageError("--format must be dot, mermaid or json");
      const packet = graphPacket(session, { level: level as GraphLevel, focus: stringFlag(args, "focus"), depth: intFlag(args, "depth", 2), format: format ?? "mermaid" });
      // dot and mermaid print the bare diagram for piping into a renderer; json and the default are packets
      if (format === "dot" || format === "mermaid") {
        process.stdout.write(`${renderGraph(packet.data, format)}\n`);
        return 0;
      }
      return emit(args, packet, 0, format === "json" ? "json" : undefined);
    }
    case "compare": {
      const [a, b, ...rest] = args.positionals;
      if (a === undefined || b === undefined || rest.length > 0) throw new UsageError("compare takes two targets");
      return emit(args, compare(session, a, b));
    }
    case "context":
      return context(session, one(args, "target")).then((p) => emit(args, p));
    case "refs": {
      const kind = stringFlag(args, "kind") ?? "all";
      if (!(REF_FILTERS as readonly string[]).includes(kind)) throw new UsageError(`--kind must be one of ${REF_FILTERS.join(", ")}`);
      return refs(session, one(args, "target"), kind as RefFilter).then((p) => emit(args, p));
    }
    case "slice": {
      const target = one(args, "target");
      const modes = (["forward", "backward", "intra"] as const).filter((m) => args.flags.has(m));
      if (modes.length > 1) throw new UsageError("use only one of --forward, --backward, --intra");
      const mode: SliceMode = modes[0] ?? "forward";
      return slice(session, target, mode, intFlag(args, "depth", DEFAULT_DEPTH), args.flags.has("effects")).then((p) => emit(args, p));
    }
    case "query":
      return runQuery(args, session);
    case "blast":
      noArgs(args, 0);
      return runBlast(args, session);
    case "check":
      noArgs(args, 0);
      return runCheck(args, session);
    case "triage": {
      noArgs(args, 2);
      const [prefix, status] = args.positionals as [string | undefined, string | undefined];
      if (prefix === undefined || status === undefined) throw new UsageError("triage needs <id-prefix> <status>");
      const by = stringFlag(args, "by");
      return triage(session, { prefix, status, note: stringFlag(args, "note") ?? "", ...(by !== undefined ? { by } : {}) }).then((p) => emit(args, p));
    }
    case "audit": {
      noArgs(args, 0);
      return audit(session, args.flags.has("refresh")).then((p) => emit(args, p, p.data.findings.some((f) => f.severity === "error") ? 1 : 0));
    }
    case "review": {
      noArgs(args, 0);
      if (args.flags.has("staged") && args.flags.has("all")) throw new UsageError("use only one of --staged, --all");
      const mode: ReviewMode = args.flags.has("staged") ? "staged" : args.flags.has("all") ? "branch" : "worktree";
      const format = formatFlag(args, ["text", "json", "markdown"]);
      return review(session, mode).then((p) => emit(args, p, changeExitCode(p.data.classification, p.data.findings.introduced), format));
    }
    case "report": {
      noArgs(args, 0);
      // the default lives in .skim, which discovery skips, so writing the report never changes the next index
      const outFlag = stringFlag(args, "out");
      const out = outFlag !== undefined ? resolve(process.cwd(), outFlag) : join(session.root, SKIM_DIR, "report.html");
      return reportData(session, stringFlag(args, "base")).then((d) => {
        writeFileSync(out, renderReport(d));
        process.stdout.write(`wrote ${out}\n`);
        return 0;
      });
    }
    case "ci": {
      noArgs(args, 0);
      const format = formatFlag(args, ["text", "markdown"]);
      const sarifPath = stringFlag(args, "sarif");
      const base = stringFlag(args, "base");
      const summaryPath = process.env.GITHUB_STEP_SUMMARY || undefined;
      return ci(session, {
        version: pkg.version,
        ...(base !== undefined ? { base } : {}),
        ...(sarifPath !== undefined ? { sarifPath: resolve(process.cwd(), sarifPath) } : {}),
        ...(summaryPath !== undefined ? { summaryPath } : {}),
      }).then((r) => {
        if (format === "markdown") process.stdout.write(`${r.markdown}\n`);
        else {
          emit(args, r.blast, 0, "text");
          process.stdout.write("\n");
          emit(args, r.check, 0, "text");
        }
        return r.code;
      });
    }
  }
}

function runQuery(args: ParsedArgs, session: Session): number {
  const [sub, ...rest] = args.positionals;
  const arity = (n: number, what: string) => {
    if (rest.length !== n) throw new UsageError(`query ${sub} takes ${what}`);
  };
  switch (sub) {
    case "callers":
    case "callees":
      arity(1, "one target");
      return emit(args, neighbors(session, rest[0]!, sub, intFlag(args, "depth", 1)));
    case "symbol":
      arity(1, "one search text");
      return emit(args, symbolSearch(session, rest[0]!, intFlag(args, "limit", 50)));
    case "path": {
      arity(2, "two targets");
      const packet = callPath(session, rest[0]!, rest[1]!, intFlag(args, "depth", DEFAULT_DEPTH));
      return emit(args, packet, packet.data.path ? 0 : 1);
    }
    default:
      throw new UsageError("query needs one of: callers, callees, symbol, path");
  }
}

async function runBlast(args: ParsedArgs, session: Session): Promise<number> {
  const format = formatFlag(args, ["text", "json", "markdown"]);
  const packet = await blast(session, stringFlag(args, "base"), stringFlag(args, "head"));
  return emit(args, packet, EXIT_CODES[packet.data.classification], format);
}

async function runCheck(args: ParsedArgs, session: Session): Promise<number> {
  const format = formatFlag(args, ["text", "json", "markdown", "sarif"]);
  const rule = stringFlag(args, "rule");
  const newSince = stringFlag(args, "new-since");
  const owner = stringFlag(args, "owner");
  const minRisk = stringFlag(args, "min-risk");
  if (minRisk !== undefined && !/^\d+$/.test(minRisk)) throw new UsageError("--min-risk must be an integer 0-100");
  const packet = await check(session, {
    hideRejected: args.flags.has("hide-rejected"),
    all: args.flags.has("all"),
    ...(rule !== undefined ? { rule } : {}),
    ...(newSince !== undefined ? { newSince } : {}),
    ...(owner !== undefined ? { owner } : {}),
    ...(minRisk !== undefined ? { minRisk: Number(minRisk) } : {}),
  });
  const code = openErrors(packet.data.findings).length > 0 ? 1 : 0;
  if (format === "sarif") {
    process.stdout.write(`${JSON.stringify(toSarif(packet.data.findings, pkg.version), null, 2)}\n`);
    return code;
  }
  return emit(args, packet, code, format);
}

async function runIndex(args: ParsedArgs): Promise<number> {
  noArgs(args, 1);
  const path = args.positionals[0];
  const root = path === undefined ? args.global.root : resolve(args.global.root, path);
  const store = open(root);
  try {
    return emit(args, indexPacket(await new Session(root, store).refresh()));
  } finally {
    store.close();
  }
}

/** blast reserves 0/1/2 for SAFE/WATCH/BREAKING and check 0/1 for its findings, so all their failures exit 3. */
function failureExitCode(command: string | undefined, err: unknown): number {
  if (command === "blast" || command === "check" || command === "review" || command === "ci" || command === "audit") return 3;
  return err instanceof UsageError || err instanceof TargetError ? 2 : 1;
}

if (import.meta.main) {
  const argv = Bun.argv.slice(2);
  let command: string | undefined;
  try {
    const args = parseArgs(argv, process.cwd());
    command = args.command;
    process.exitCode = await run(args);
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    process.stderr.write(`skim: ${message}\n`);
    if (err instanceof UsageError) process.stderr.write(USAGE);
    process.exitCode = failureExitCode(command ?? argv.find((a) => !a.startsWith("--")), err);
  }
}
