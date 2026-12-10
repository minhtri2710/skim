import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import pkg from "../../package.json" with { type: "json" };
import { blast, callPath, check, context, guide, indexPacket, neighbors, outline, Session, slice, symbolSearch } from "../ops.ts";
import { envelope, renderText, type Packet } from "../output/packet.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import { open } from "../store/db.ts";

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
function createServer(root: string): { server: McpServer; close: () => void } {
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
    { title: "File outline", description: "Symbols of one file with line ranges, signatures, entry points and side effects.", inputSchema: { file: z.string().min(1).describe("root-relative file path"), budget: BUDGET }, annotations: readOnly },
    read((a: { file: string; budget?: number | undefined }) => outline(session, a.file)),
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
      description: "Run architecture (forbidden imports, layers, cycles) and idempotency rules; findings include evidence paths. With decision.enabled in .skim-rules.yaml, each finding also gets a verdict from a System One decision model (cached until its evidence changes).",
      inputSchema: { rule: z.string().optional().describe('rule id or family, e.g. "idempotency" or "forbidden:ui-not-to-db"'), hideRejected: z.boolean().default(false), budget: BUDGET },
      annotations: { readOnlyHint: true, openWorldHint: true },
    },
    read((a: { rule?: string | undefined; hideRejected: boolean; budget?: number | undefined }) => check(session, { hideRejected: a.hideRejected, ...(a.rule !== undefined ? { rule: a.rule } : {}) })),
  );
  return { server, close: () => store.close() };
}

/** Serves MCP over stdio until the client disconnects. Only protocol messages go to stdout. */
export async function serveStdio(root: string): Promise<void> {
  const { server, close } = createServer(root);
  const transport = new StdioServerTransport();
  const closed = new Promise<void>((resolve) => {
    transport.onclose = resolve;
  });
  await server.connect(transport);
  log(`serving ${root}`);
  process.stdin.on("end", () => void server.close());
  await closed;
  close();
}
