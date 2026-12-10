import { cpSync, mkdtempSync, rmSync, writeFileSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");
const tmps: string[] = [];

function copyFixture(): string {
  const dir = mkdtempSync(join(tmpdir(), "skim-watch-"));
  tmps.push(dir);
  cpSync(FIXTURE, dir, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  return dir;
}

afterEach(() => {
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

/** Collects a stream's text and resolves waits for a pattern. */
class Lines {
  text = "";
  private waiters: { re: RegExp; from: number; resolve: (s: string) => void }[] = [];
  push(chunk: string): void {
    this.text += chunk;
    this.waiters = this.waiters.filter((w) => {
      const m = w.re.exec(this.text.slice(w.from));
      if (m) w.resolve(m[0]);
      return !m;
    });
  }
  /** Resolves with the first match of re in text written after the call (or after from). */
  wait(re: RegExp, timeoutMs: number, from = this.text.length): Promise<string> {
    const m = re.exec(this.text.slice(from));
    if (m) return Promise.resolve(m[0]);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`timed out after ${timeoutMs} ms waiting for ${re}; output:\n${this.text}`)), timeoutMs);
      this.waiters.push({ re, from, resolve: (s) => (clearTimeout(timer), resolve(s)) });
    });
  }
}

async function pump(stream: ReadableStream<Uint8Array>, into: Lines): Promise<void> {
  const decoder = new TextDecoder();
  for await (const chunk of stream) into.push(decoder.decode(chunk, { stream: true }));
}

describe("skim watch", () => {
  test("reindexes an edited file and picks up a new file within 2 s, then stops on SIGINT", async () => {
    const root = copyFixture();
    const proc = Bun.spawn(["bun", CLI, "watch", "--root", root, "--interval", "100"], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
    const err = new Lines();
    const pumping = pump(proc.stderr, err);
    try {
      // the first round indexes the whole project; it may take long on a loaded machine
      await err.wait(/reindexed \d+ files: \d+ re-extracted/, 60_000, 0);

      const db = join(root, "src", "db.ts");
      let started = Date.now();
      let from = err.text.length;
      writeFileSync(db, `${readFileSync(db, "utf8")}\nexport function watchedEdit(): number {\n  return 1;\n}\n`);
      await err.wait(/reindexed .*re-extracted \([^)]*src\/db\.ts/, 10_000, from);
      expect(Date.now() - started).toBeLessThan(2000);

      started = Date.now();
      from = err.text.length;
      writeFileSync(join(root, "src", "added.ts"), "export const added = 1;\n");
      await err.wait(/reindexed .*re-extracted \([^)]*src\/added\.ts/, 10_000, from);
      expect(Date.now() - started).toBeLessThan(2000);

      proc.kill("SIGINT");
      expect(await proc.exited).toBe(0);
      await pumping;
      expect(err.text).toContain("skim watch: stopped");
    } finally {
      proc.kill();
    }
  }, 90_000);

  test("rejects an interval below the minimum", () => {
    const r = Bun.spawnSync(["bun", CLI, "watch", "--root", copyFixture(), "--interval", "50"], { stdout: "pipe", stderr: "pipe" });
    expect(r.exitCode).toBe(2);
    expect(r.stderr.toString()).toContain("--interval must be at least 100");
  });
});

describe("skim mcp --watch", () => {
  test("reindexes in the background, logs to stderr and keeps stdout protocol-only", async () => {
    const root = copyFixture();
    const err = new Lines();
    const transport = new StdioClientTransport({ command: "bun", args: [CLI, "mcp", "--root", root, "--watch", "--interval", "100"], stderr: "pipe" });
    transport.stderr?.on("data", (chunk: Buffer) => err.push(chunk.toString()));
    const client = new Client({ name: "skim-watch-test", version: "0" });
    await client.connect(transport);
    try {
      await err.wait(/skim mcp: watch: reindexed/, 60_000, 0);
      const from = err.text.length;
      writeFileSync(join(root, "src", "fresh.ts"), "export function freshlyAdded(): void {}\n");
      await err.wait(/watch: reindexed .*src\/fresh\.ts/, 10_000, from);
      // a protocol call still works, and finds the symbol the watcher indexed
      const r = (await client.callTool({ name: "skim_symbol_search", arguments: { query: "freshlyAdded" } })) as { content: { text: string }[] };
      expect(r.content[0]!.text).toContain("src/fresh.ts:freshlyAdded");
    } finally {
      await client.close();
    }
  }, 90_000);
});
