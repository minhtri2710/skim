import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import pkg from "../../package.json" with { type: "json" };
import { deps } from "../nav/deps.ts";
import { discover } from "../nav/discover.ts";
import { show } from "../nav/show.ts";
import { REF_FILTERS, refs } from "../refs/refs.ts";
import { MCP_INSTRUCTIONS } from "../guide.ts";
import { audit, blast, callPath, check, context, explore, EXPLORE_BUDGET, EXPLORE_DEPTHS, neighbors, Session, slice } from "../ops.ts";
import { review } from "../review/review.ts";
import { GRAPH_LEVELS, graphPacket } from "../graph/graph.ts";
import { envelope, renderText, type Packet } from "../output/packet.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import { TargetError } from "../slice/target.ts";
import { open } from "../store/db.ts";
import { startWatch } from "../watch.ts";

const TARGET = z
  .string()
  .min(3)
  .describe('"<relpath>:<qualifiedName>", "<relpath>:<line>" or "<relpath>:<start>-<end>", e.g. "src/db.ts:saveOrder" or "src/db.ts:8"');
const BUDGET = z.number().int().min(50).optional().describe("approximate token budget of the answer (chars/4): the text and the structured data are compacted to fit");
const DEPTH = (fallback: number) => z.number().int().min(1).max(50).default(fallback);
const TRACE_MODES = ["callers", "callees", "path", "deps", "graph"] as const;

function log(message: string): void {
  process.stderr.write(`skim mcp: ${message}\n`);
}

/** A tool answer: the rendered packet as text plus the JSON envelope (data, confidence, caveats, Next), both within the budget. */
function answer(packet: Packet, budget: number | undefined): CallToolResult {
  return {
    content: [{ type: "text", text: renderText(packet, "mcp", budget) }],
    structuredContent: envelope(packet, "mcp", budget) as Record<string, unknown>,
  };
}

function failure(err: unknown): CallToolResult {
  const message = err instanceof Error ? err.message : String(err);
  log(message);
  return { content: [{ type: "text", text: `error: ${message}` }], isError: true };
}

function need<T>(value: T | undefined, what: string): T {
  if (value === undefined) throw new TargetError(what);
  return value;
}

/** Builds the MCP server for one project root; every tool refreshes the index first, so none answers from stale facts. */
function createServer(root: string): { server: McpServer; session: Session; close: () => void } {
  const store = open(root);
  const session = new Session(root, store);
  const server = new McpServer({ name: "skim", version: pkg.version }, { instructions: MCP_INSTRUCTIONS });

  const read = <A extends { budget?: number | undefined }>(build: (a: A) => Packet | Promise<Packet>, budgetOf: (a: A) => number | undefined = (a) => a.budget) => async (args: A): Promise<CallToolResult> => {
    try {
      await session.refresh();
      return answer(await build(args), budgetOf(args));
    } catch (err) {
      return failure(err);
    }
  };
  const readOnly = { readOnlyHint: true, openWorldHint: false };

  server.registerTool(
    "skim_explore",
    {
      title: "Explore",
      description:
        "Start here. No query: a brief of the repository or of scope (a directory: overview and repo map; a file: outline, imports and dependents, exported symbols by callers and effects). query naming one symbol (a target or the only symbol of that name): its context, plus references and the file's imports with depth=deep. Any other query: matching symbols, files and lines, with the callers, callees and effects of the best matches and a repo map around them. The answer fits budget (default 2048 tokens brief, 6144 deep).",
      inputSchema: {
        query: z.string().optional().describe("a target, a symbol name or text to search; omit for a brief"),
        scope: z.string().default("").describe("a directory or file (root-relative) to brief or to search under"),
        depth: z.enum(EXPLORE_DEPTHS).default("brief"),
        budget: BUDGET,
      },
      annotations: readOnly,
    },
    read(
      (a: { query?: string | undefined; scope: string; depth: (typeof EXPLORE_DEPTHS)[number]; budget?: number | undefined }) =>
        explore(session, { query: a.query, scope: a.scope, depth: a.depth, budget: a.budget ?? EXPLORE_BUDGET[a.depth] }),
      (a) => a.budget ?? EXPLORE_BUDGET[a.depth],
    ),
  );
  server.registerTool(
    "skim_discover",
    {
      title: "Discover",
      description: "Find where a name or text occurs: matching symbols first, then file paths, then lines of workspace files classified as code, comment or string. Smart case; zero matches return recovery hints.",
      inputSchema: {
        query: z.string().min(1),
        in: z.enum(["code", "comments", "strings", "all"]).default("all"),
        regex: z.boolean().default(false),
        scope: z.string().default("").describe("restrict to a file or directory (root-relative)"),
        budget: BUDGET,
      },
      annotations: readOnly,
    },
    read((a: { query: string; in: "code" | "comments" | "strings" | "all"; regex: boolean; scope: string; budget?: number | undefined }) =>
      discover(session, a.query, { in: a.in, regex: a.regex, scope: a.scope }),
    ),
  );
  server.registerTool(
    "skim_context",
    {
      title: "Symbol context",
      description: "Source, flow map (entry/decision/loop/action/return nodes with reads, writes and calls), direct callers and callees, and own and transitive side effects of a target. A line target also returns the statement slice of the calls on that line.",
      inputSchema: { target: TARGET, budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { target: string; budget?: number | undefined }) => context(session, a.target)),
  );
  server.registerTool(
    "skim_show",
    {
      title: "Read source",
      description:
        'Numbered lines of one or more comma-separated targets: a file, line ranges ("src/a.ts:3-9,20-25"), a symbol ("src/a.ts:Class.method"), a markdown section ("README.md:Install") or a YAML/JSON key ("config.yaml:server.port").',
      inputSchema: { targets: z.string().min(1), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { targets: string; budget?: number | undefined }) => show(session, a.targets)),
  );
  server.registerTool(
    "skim_refs",
    {
      title: "References",
      description: "Every reference to a symbol grouped by file with line snippets: calls (also through the interface or base members it implements), reads, writes, type names and import/export clauses. kind filters one of them.",
      inputSchema: { target: TARGET, kind: z.enum(REF_FILTERS).default("all"), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { target: string; kind: (typeof REF_FILTERS)[number]; budget?: number | undefined }) => refs(session, a.target, a.kind)),
  );
  server.registerTool(
    "skim_trace",
    {
      title: "Trace calls and dependencies",
      description:
        "mode=callers or callees: transitive callers or callees of target up to depth (default 1), with the edge that reached each. mode=path: shortest call path from target to to. mode=deps: project files a file (target) imports, its external modules and the files that import it. mode=graph: dependency graph at level symbol (calls), module (imports, default) or project, as Mermaid (or JSON in structuredContent only), within depth hops (default 2) of target when given.",
      inputSchema: {
        mode: z.enum(TRACE_MODES),
        target: z.string().min(1).optional().describe("a symbol target (callers, callees, path, graph at symbol level), a file (deps, graph at module level) or a project name (graph at project level)"),
        to: z.string().min(3).optional().describe("mode=path: the target to reach"),
        depth: z.number().int().min(1).max(50).optional(),
        level: z.enum(GRAPH_LEVELS).default("module").describe("mode=graph"),
        format: z.enum(["mermaid", "json"]).default("mermaid").describe("mode=graph"),
        budget: BUDGET,
      },
      annotations: readOnly,
    },
    read(
      (a: {
        mode: (typeof TRACE_MODES)[number];
        target?: string | undefined;
        to?: string | undefined;
        depth?: number | undefined;
        level: (typeof GRAPH_LEVELS)[number];
        format: "mermaid" | "json";
        budget?: number | undefined;
      }) => {
        switch (a.mode) {
          case "callers":
          case "callees":
            return neighbors(session, need(a.target, `mode=${a.mode} needs a target`), a.mode, a.depth ?? 1);
          case "path":
            return callPath(session, need(a.target, "mode=path needs a target (the start)"), need(a.to, "mode=path needs to (the target to reach)"), a.depth ?? DEFAULT_DEPTH);
          case "deps":
            return deps(session, need(a.target, "mode=deps needs a target (a file)"));
          case "graph":
            return graphPacket(session, { level: a.level, format: a.format, focus: a.target, depth: a.depth ?? 2 });
        }
      },
    ),
  );
  server.registerTool(
    "skim_slice",
    {
      title: "Program slice",
      description: "forward: functions on call paths from the target to side effects (effects=true adds the statement slice of each effect). backward: callers up to entry points. intra: statement-level slice of the calls on a <relpath>:<line> target.",
      inputSchema: { target: TARGET, mode: z.enum(["forward", "backward", "intra"]).default("forward"), effects: z.boolean().default(false), depth: DEPTH(DEFAULT_DEPTH), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { target: string; mode: "forward" | "backward" | "intra"; effects: boolean; depth: number; budget?: number | undefined }) => slice(session, a.target, a.mode, a.depth, a.effects)),
  );
  server.registerTool(
    "skim_review",
    {
      title: "Review a change",
      description:
        "Without base or head: evidence for reviewing uncommitted work: changed symbols with signatures before and after, outlines of untracked files, the blast classification, and rule findings the change introduces or resolves (mode worktree, the default: staged, unstaged and untracked changes against HEAD; staged: the git index against HEAD; branch: the working tree against the merge-base with origin/main, else main, else HEAD~1). With base and/or head (git refs; head defaults to the working tree): the blast radius of that range: SAFE, WATCH (reaches entry points or side effects) or BREAKING (changed exported contract with users in other files, removed route or topic).",
      inputSchema: { mode: z.enum(["worktree", "staged", "branch"]).optional(), base: z.string().optional(), head: z.string().optional(), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { mode?: "worktree" | "staged" | "branch" | undefined; base?: string | undefined; head?: string | undefined; budget?: number | undefined }) => {
      if (a.base === undefined && a.head === undefined) return review(session, a.mode ?? "worktree");
      if (a.mode !== undefined) throw new TargetError("give mode, or base/head for a blast radius, not both");
      return blast(session, a.base, a.head);
    }),
  );
  server.registerTool(
    "skim_check",
    {
      title: "Rule findings",
      description:
        "Run every rule (architecture, idempotency, taint, unused code, secrets, IaC, cached vulnerabilities); open findings sorted by risk 0-100 (severity x reachability from entry points x confidence), each with evidence paths and its owner (CODEOWNERS, else git blame). Findings triaged in .skim-triage.yaml are hidden unless all is set. With decision.enabled in .skim-rules.yaml, each finding also gets a verdict from a System One decision model (cached until its evidence changes).",
      inputSchema: {
        rule: z.string().optional().describe('rule id or family, e.g. "idempotency" or "forbidden:ui-not-to-db"'),
        hideRejected: z.boolean().default(false),
        newSince: z.string().optional().describe("git ref: report only findings that did not exist at this revision"),
        all: z.boolean().default(false).describe("also show triaged findings with their status"),
        owner: z.string().optional().describe('only findings of this owner, e.g. "@org/team" or a git author name'),
        minRisk: z.number().int().min(0).max(100).optional(),
        budget: BUDGET,
      },
      annotations: { readOnlyHint: true, openWorldHint: true },
    },
    read((a: { rule?: string | undefined; hideRejected: boolean; newSince?: string | undefined; all: boolean; owner?: string | undefined; minRisk?: number | undefined; budget?: number | undefined }) =>
      check(session, {
        hideRejected: a.hideRejected,
        all: a.all,
        ...(a.rule !== undefined ? { rule: a.rule } : {}),
        ...(a.newSince !== undefined ? { newSince: a.newSince } : {}),
        ...(a.owner !== undefined ? { owner: a.owner } : {}),
        ...(a.minRisk !== undefined ? { minRisk: a.minRisk } : {}),
      }),
    ),
  );
  server.registerTool(
    "skim_audit",
    {
      title: "Dependency vulnerability audit (uses the network)",
      description:
        "USES THE NETWORK: sends every locked package name and version from the lockfiles to OSV (https://api.osv.dev, or SKIM_OSV_URL) and returns known vulnerabilities with severity, fixed versions and whether entry points reach code importing the package. Results are cached in .skim/osv; refresh ignores the cache. skim_check shows the cached results without network access.",
      inputSchema: { refresh: z.boolean().default(false), budget: BUDGET },
      annotations: { readOnlyHint: false, idempotentHint: true, openWorldHint: true },
    },
    read((a: { refresh: boolean; budget?: number | undefined }) => audit(session, a.refresh)),
  );
  return { server, session, close: () => store.close() };
}

/**
 * Serves MCP over stdio until the client disconnects. Only protocol messages go to stdout. With
 * watchIntervalMs, a polling watcher keeps the index current between calls and logs to stderr.
 */
export async function serveStdio(root: string, watchIntervalMs?: number): Promise<void> {
  const { server, session, close } = createServer(root);
  const transport = new StdioServerTransport();
  const closed = new Promise<void>((resolve) => {
    transport.onclose = resolve;
  });
  await server.connect(transport);
  log(`serving ${root}`);
  process.stdin.on("end", () => void server.close());
  const watcher = watchIntervalMs === undefined ? undefined : startWatch(session, watchIntervalMs, (line) => log(`watch: ${line}`));
  await closed;
  await watcher?.stop();
  close();
}
