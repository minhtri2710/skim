import { cpSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { TS_LIBS } from "../src/extract/tslibs.ts";
import { openDatabase } from "../src/store/db.ts";

const REPO = join(import.meta.dir, "..");
const tmp = mkdtempSync(join(tmpdir(), "skim-build-"));
afterAll(() => rmSync(tmp, { recursive: true, force: true }));

function sh(cmd: string[], cwd: string): { code: number; out: string } {
  const r = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  return { code: r.exitCode, out: r.stdout.toString() + r.stderr.toString() };
}

describe("single binary", () => {
  test("the embedded TypeScript libraries are every lib file of the installed typescript", () => {
    const installed = readdirSync(join(REPO, "node_modules", "typescript", "lib")).filter((f) => /^lib\..*\.d\.ts$/.test(f));
    expect(TS_LIBS.map((f) => basename(f)).sort()).toEqual(installed.sort());
  });

  test("bun run build makes a binary that, outside the repo, answers like bun src/cli.ts and serves MCP", async () => {
    const build = sh(["bun", "run", "build"], REPO);
    expect(build.code).toBe(0);
    // run a copy, away from the repo and its node_modules
    const bin = join(tmp, "skim");
    cpSync(join(REPO, "dist", "skim"), bin);
    const commands = [
      ["index", "--root", "poly"],
      ["query", "callees", "kt/src/main/kotlin/com/shop/App.kt:App.run", "--root", "poly"],
      ["index", "--root", "app"],
      ["slice", "src/routes/webhooks.ts:handleRefund", "--forward", "--effects", "--root", "app"],
    ];
    const outputs = (variant: string, program: string[]) => {
      const dir = join(tmp, variant);
      for (const f of ["poly", "app"]) cpSync(join(REPO, "test", "fixtures", f), join(dir, f), { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
      return commands.map((c) => sh([...program, ...c], dir));
    };
    const fromBinary = outputs("bin", [bin]);
    const fromSource = outputs("src", ["bun", join(REPO, "src", "cli.ts")]);
    expect(fromBinary.map((r) => r.code)).toEqual([0, 0, 0, 0]);
    expect(fromBinary).toEqual(fromSource);
    // the indexes are equal too, and calls on built-in types resolved through the embedded TypeScript libraries
    const dump = (variant: string, project: string) => {
      const store = openDatabase(join(tmp, variant, project, ".skim", "skim.db"));
      try {
        return JSON.stringify(store.dump());
      } finally {
        store.close();
      }
    };
    for (const p of ["poly", "app"]) expect(dump("bin", p)).toBe(dump("src", p));
    expect(dump("bin", "app")).toContain("ext:global#Array.reduce");

    // the binary serves MCP over stdio, and install registers the binary itself as the server command
    const client = new Client({ name: "skim-build-test", version: "0" });
    await client.connect(new StdioClientTransport({ command: bin, args: ["mcp", "--root", join(tmp, "bin", "app")], stderr: "pipe" }));
    try {
      const { tools } = await client.listTools();
      expect(tools.map((t) => t.name)).toContain("skim_slice");
    } finally {
      await client.close();
    }
    const inst = join(tmp, "inst");
    cpSync(join(REPO, "test", "fixtures", "app"), inst, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
    expect(sh([bin, "install", "--target", "claude-code"], inst).code).toBe(0);
    const entry = JSON.parse(readFileSync(join(inst, ".mcp.json"), "utf8")).mcpServers.skim;
    expect(entry.args).toEqual(["mcp", "--root", expect.stringMatching(/inst$/)]);
    expect(realpathSync(entry.command)).toBe(realpathSync(bin));
  }, 60_000);
});
