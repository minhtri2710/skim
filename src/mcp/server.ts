import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import pkg from "../../package.json" with { type: "json" };
import { compare } from "../nav/compare.ts";
import { deps } from "../nav/deps.ts";
import { discover } from "../nav/discover.ts";
import { DEFAULT_MAP_BUDGET, repoMap } from "../nav/map.ts";
import { outline } from "../nav/outline.ts";
import { overview } from "../nav/overview.ts";
import { show } from "../nav/show.ts";
import { REF_FILTERS, refs } from "../refs/refs.ts";
import { audit, blast, callPath, check, context, guide, indexPacket, neighbors, Session, slice, symbolSearch } from "../ops.ts";
import { review } from "../review/review.ts";
import { GRAPH_LEVELS, graphPacket } from "../graph/graph.ts";
import { envelope, renderText, type Packet } from "../output/packet.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import { open } from "../store/db.ts";
import { startWatch } from "../watch.ts";

const TARGET = z
  .string()
  .min(3)
  .describe('"<relpath>:<qualifiedName>", "<relpath>:<line>" or "<relpath>:<start>-<end>", e.g. "src/db.ts:saveOrder" or "src/db.ts:8"');
const BUDGET = z.number().int().min(50).optional().describe("approximate token budget for the text answer (chars/4); output is compacted to fit");
const DEPTH = (fallback: number) => z.number().int().min(1).max(50).default(fallback);

function log(message: string): void {
  process.stderr.write(`skim mcp: ${message}\n`);
}

/** A tool answer: the rendered packet as text plus the JSON envelope (data, confidence, caveats, Next). */
function answer(packet: Packet, budget: number | undefined): CallToolResult {
  return {
    content: [{ type: "text", text: renderText(packet, "mcp", budget) }],
    structuredContent: envelope(packet, "mcp") as Record<string, unknown>,
  };
}

function failure(err: unknown): CallToolResult {
  const message = err instanceof Error ? err.message : String(err);
  log(message);
  return { content: [{ type: "text", text: `error: ${message}` }], isError: true };
}

/** Builds the MCP server for one project root; read tools refresh the index first, so they never answer from stale facts. */
function createServer(root: string): { server: McpServer; session: Session; close: () => void } {
  const store = open(root);
  const session = new Session(root, store);
  const server = new McpServer({ name: "skim", version: pkg.version });

  const read = <A extends { budget?: number | undefined }>(build: (a: A) => Packet | Promise<Packet>) => async (args: A): Promise<CallToolResult> => {
    try {
      await session.refresh();
      return answer(await build(args), args.budget);
    } catch (err) {
      return failure(err);
    }
  };
  const readOnly = { readOnlyHint: true, openWorldHint: false };

  server.registerTool(
    "skim_guide",
    { title: "Usage guide", description: "Which skim tool answers which question, the target syntax, and how to read confidence, caveats and Next lines. Call this first.", inputSchema: {}, annotations: readOnly },
    async () => answer(guide(), undefined),
  );
  server.registerTool(
    "skim_index",
    { title: "Index", description: "Incrementally re-index the project (only files whose Merkle hash changed) and return a summary.", inputSchema: {}, annotations: { readOnlyHint: false, idempotentHint: true, openWorldHint: false } },
    async () => {
      try {
        return answer(indexPacket(await session.refresh()), undefined);
      } catch (err) {
        return failure(err);
      }
    },
  );
  server.registerTool(
    "skim_symbol_search",
    { title: "Find symbols", description: "Find functions, methods, classes and variables by name, qualified name substring or path.", inputSchema: { query: z.string().min(1), limit: z.number().int().min(1).max(500).default(30), budget: BUDGET }, annotations: readOnly },
    read((a: { query: string; limit: number; budget?: number | undefined }) => symbolSearch(session, a.query, a.limit)),
  );
  server.registerTool(
    "skim_outline",
    {
      title: "File outline",
      description: "Structure of any workspace file: symbols of code (line ranges, signatures, entry points, side effects), markdown headings, YAML/JSON keys to depth 2, or the first lines of other text.",
      inputSchema: { file: z.string().min(1).describe("root-relative file path"), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { file: string; budget?: number | undefined }) => outline(session, a.file)),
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
    "skim_deps",
    { title: "File dependencies", description: "Project files a file imports, the external modules it uses, and the project files that import it, for any indexed language.", inputSchema: { file: z.string().min(1), budget: BUDGET }, annotations: readOnly },
    read((a: { file: string; budget?: number | undefined }) => deps(session, a.file)),
  );
  server.registerTool(
    "skim_graph",
    {
      title: "Dependency graph",
      description:
        "Dependency graph at symbol (calls), module (imports) or project level, as a Mermaid diagram (or JSON in structuredContent only), optionally limited to depth hops around a focus symbol, file or project.",
      inputSchema: {
        level: z.enum(GRAPH_LEVELS).default("module"),
        format: z.enum(["mermaid", "json"]).default("mermaid"),
        focus: z.string().min(1).optional().describe("symbol target (symbol level), file (module level) or project name (project level)"),
        depth: DEPTH(2),
        budget: BUDGET,
      },
      annotations: readOnly,
    },
    read((a: { level: (typeof GRAPH_LEVELS)[number]; format: "mermaid" | "json"; focus?: string | undefined; depth: number; budget?: number | undefined }) =>
      graphPacket(session, { level: a.level, format: a.format, focus: a.focus, depth: a.depth }),
    ),
  );
  server.registerTool(
    "skim_overview",
    {
      title: "Codebase overview",
      description: "Skeleton of each project: languages with file counts and analysis depth, directories, entry points, most-imported modules and side-effect summary. Start here in an unknown codebase.",
      inputSchema: { scope: z.string().default("").describe("restrict to a directory (root-relative)"), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { scope: string; budget?: number | undefined }) => overview(session, a.scope)),
  );
  server.registerTool(
    "skim_map",
    {
      title: "Repo map",
      description:
        "Files ranked by PageRank over the references between them (calls, type uses, reads, imports), personalized toward focus targets or else the working-tree changes, each with the signatures of its most used symbols, filled in rank order until the token budget is used. Use it to pick what to read in a large codebase.",
      inputSchema: {
        focus: z.string().min(1).optional().describe("comma-separated files or symbol targets to rank around"),
        budget: z.number().int().min(50).default(DEFAULT_MAP_BUDGET).describe("token budget of the map (chars/4)"),
      },
      annotations: readOnly,
    },
    read((a: { focus?: string | undefined; budget: number }) => repoMap(session, a.focus, a.budget)),
  );
  server.registerTool(
    "skim_compare",
    { title: "Compare targets", description: "Two targets side by side: signature, size, direct callers and callees (shared and distinct) and transitive side effects.", inputSchema: { a: TARGET, b: TARGET, budget: BUDGET }, annotations: readOnly },
    read((a: { a: string; b: string; budget?: number | undefined }) => compare(session, a.a, a.b)),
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
    "skim_refs",
    {
      title: "References",
      description: "Every reference to a symbol grouped by file with line snippets: calls (also through the interface or base members it implements), reads, writes, type names and import/export clauses. kind filters one of them.",
      inputSchema: { target: TARGET, kind: z.enum(REF_FILTERS).default("all"), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { target: string; kind: (typeof REF_FILTERS)[number]; budget?: number | undefined }) => refs(session, a.target, a.kind)),
  );
  for (const direction of ["callers", "callees"] as const) {
    server.registerTool(
      `skim_${direction}`,
      { title: direction === "callers" ? "Callers" : "Callees", description: `Transitive ${direction} of a target up to a depth, with the edge that reached each one.`, inputSchema: { target: TARGET, depth: DEPTH(1), budget: BUDGET }, annotations: readOnly },
      read((a: { target: string; depth: number; budget?: number | undefined }) => neighbors(session, a.target, direction, a.depth)),
    );
  }
  server.registerTool(
    "skim_path",
    { title: "Call path", description: "Shortest call path from one target to another.", inputSchema: { from: TARGET, to: TARGET, depth: DEPTH(DEFAULT_DEPTH), budget: BUDGET }, annotations: readOnly },
    read((a: { from: string; to: string; depth: number; budget?: number | undefined }) => callPath(session, a.from, a.to, a.depth)),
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
    "skim_blast",
    {
      title: "Blast radius",
      description: "Classify a change as SAFE, WATCH (reaches entry points or side effects) or BREAKING (changed exported contract with users in other files, removed route or topic). Default base: merge-base with origin/main, else main, else HEAD~1; default head: the working tree.",
      inputSchema: { base: z.string().optional(), head: z.string().optional(), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { base?: string | undefined; head?: string | undefined; budget?: number | undefined }) => blast(session, a.base, a.head)),
  );
  server.registerTool(
    "skim_check",
    {
      title: "Rule findings",
      description:
        "Run every rule (architecture, idempotency, taint, secrets, IaC, cached vulnerabilities); open findings sorted by risk 0-100 (severity x reachability from entry points x confidence), each with evidence paths and its owner (CODEOWNERS, else git blame). Findings triaged in .skim-triage.yaml are hidden unless all is set. With decision.enabled in .skim-rules.yaml, each finding also gets a verdict from a System One decision model (cached until its evidence changes).",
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
  server.registerTool(
    "skim_review",
    {
      title: "Review a change",
      description:
        "Evidence for reviewing uncommitted work: changed symbols with signatures before and after, outlines of untracked files, the blast classification, and rule findings the change introduces or resolves. mode worktree (default): staged, unstaged and untracked changes against HEAD; staged: the git index against HEAD; branch: the working tree against the blast base.",
      inputSchema: { mode: z.enum(["worktree", "staged", "branch"]).default("worktree"), budget: BUDGET },
      annotations: readOnly,
    },
    read((a: { mode: "worktree" | "staged" | "branch"; budget?: number | undefined }) => review(session, a.mode)),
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
