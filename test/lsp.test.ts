import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { LSP_CONFIDENCE } from "../src/lsp/backend.ts";
import { Session } from "../src/ops.ts";
import { refs } from "../src/refs/refs.ts";
import { openDatabase } from "../src/store/db.ts";
import { indexAt } from "./helpers.ts";

const TYPED = join(import.meta.dir, "fixtures", "typed");
const FAKE = join(import.meta.dir, "fixtures", "lsp", "fake-server.ts");
const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

const UNTYPED = "py/svc/service.py#untyped";
// x.close() in py/svc/service.py (0-based line 23, "close" at character 6) -> Email.close in notify.py
const ANSWERS = { "service.py:23:6": [{ file: "py/svc/notify.py", line: 11, character: 8 }] };

function setup(opts: { command?: string[]; hang?: boolean; timeoutMs?: number } = {}) {
  const root = mkdtempSync(join(tmpdir(), "skim-lsp-"));
  tmps.push(root);
  cpSync(join(TYPED, "py"), join(root, "py"), { recursive: true });
  const log = join(root, "requests.log");
  const config = join(root, "fake.json");
  writeFileSync(config, JSON.stringify({ root, log, hang: opts.hang ?? false, answers: ANSWERS }));
  const command = opts.command ?? [process.execPath, FAKE, config];
  writeFileSync(
    join(root, ".skim-rules.yaml"),
    ["exclude: ['requests\\.log$', 'fake\\.json$']", "lsp:", "  enabled: true", `  timeoutMs: ${opts.timeoutMs ?? 5000}`, "  servers:", `    python: { command: ${JSON.stringify(command)} }`].join("\n"),
  );
  const requests = () => (existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter((l) => l !== "") : []);
  return { root, requests };
}

describe("opt-in LSP backend", () => {
  test("an unresolved call becomes an lsp edge; a warm reindex sends no requests", async () => {
    const { root, requests } = setup();
    const store = openDatabase(":memory:");
    const report = await indexAt(root, store);
    expect(report.caveats).toEqual([]);
    const calls = store.edgesFrom(UNTYPED).filter((e) => e.kind === "calls");
    expect(calls.map((e) => [e.toId, e.provenance.source, e.provenance.confidence])).toEqual([["py/svc/notify.py#Email.close", "lsp", LSP_CONFIDENCE]]);
    expect(requests().filter((m) => m === "textDocument/definition").length).toBeGreaterThan(0);
    expect(requests().filter((m) => m.startsWith("pid ")).length).toBe(1);
    // a fresh store with the same .skim cache: every file is re-extracted, but the answers come from the cache
    const before = requests().length;
    const warm = openDatabase(":memory:");
    const again = await indexAt(root, warm);
    expect(again.lspRequests).toBe(0);
    expect(requests().length).toBe(before);
    expect(JSON.stringify(warm.dump().edges)).toBe(JSON.stringify(store.dump().edges));
    // an unchanged tree re-extracts nothing and asks nothing
    expect((await indexAt(root, store)).lspRequests).toBe(0);
    expect(requests().length).toBe(before);
  });

  test("a missing server binary is a caveat and the index still succeeds with scope edges", async () => {
    const { root } = setup({ command: ["skim-no-such-language-server"] });
    const store = openDatabase(":memory:");
    const report = await indexAt(root, store);
    expect(report.caveats).toEqual(["lsp: python server 'skim-no-such-language-server' is not on PATH; python calls use scope resolution only"]);
    expect(store.edgesFrom(UNTYPED).map((e) => [e.toId, e.provenance.source])).toEqual([["unresolved:close", "scope"]]);
  });

  test("a server that does not answer is killed after timeoutMs and scope edges stay", async () => {
    const { root, requests } = setup({ hang: true, timeoutMs: 300 });
    const store = openDatabase(":memory:");
    const started = Date.now();
    const report = await indexAt(root, store);
    expect(Date.now() - started).toBeLessThan(5000);
    expect(report.caveats).toEqual(["lsp: python server '" + process.execPath + "' failed (no answer within 300 ms, killed); remaining python calls use scope resolution only"]);
    expect(requests()).toContain("textDocument/definition");
    const pid = Number(requests().find((l) => l.startsWith("pid "))!.slice(4));
    expect(() => process.kill(pid, 0)).toThrow();
    expect(store.edgesFrom(UNTYPED).map((e) => [e.toId, e.provenance.source])).toEqual([["unresolved:close", "scope"]]);
  });
  test("refs adds the language server's references and marks the ones it confirms", async () => {
    const { root, requests } = setup();
    // Email.close is declared at notify.py line 12 ("close" at 0-based 11:8). The server confirms the typed call on
    // line 11 and adds the untyped x.close() on line 24; the index alone has line 17 (a typed parameter)
    writeFileSync(
      join(root, "fake.json"),
      JSON.stringify({
        root,
        log: join(root, "requests.log"),
        answers: ANSWERS,
        references: { "notify.py:11:8": [{ file: "py/svc/service.py", line: 10, character: 14 }, { file: "py/svc/service.py", line: 23, character: 6 }] },
      }),
    );
    const session = new Session(root, openDatabase(":memory:"));
    await session.refresh();
    const p = await refs(session, "py/svc/notify.py:Email.close", "all");
    expect(p.data.refs.map((h) => [h.line, h.kind, h.source, h.confidence])).toEqual([
      [11, "call", "lsp", LSP_CONFIDENCE],
      [17, "call", "scope", 0.85],
      [24, "call", "lsp", LSP_CONFIDENCE],
    ]);
    expect(requests()).toContain("textDocument/references");
  });
});
