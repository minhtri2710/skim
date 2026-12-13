import { cpSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { GUIDE } from "../src/guide.ts";
import { confidenceOf, envelope, estimateTokens, renderStep, renderText, type Packet } from "../src/output/packet.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");

function packet(): Packet<{ n: number }> {
  return {
    title: "t",
    sections: [
      { title: "A", lines: Array.from({ length: 60 }, (_, i) => `a${i} ${"x".repeat(40)}`), priority: -1 },
      { title: "B", lines: Array.from({ length: 60 }, (_, i) => `b${i} ${"y".repeat(40)}`), priority: 1 },
      { title: "C", lines: ["c0"] },
    ],
    evidence: [{ source: "ast", confidence: 1 }, { source: "type", confidence: 0.8 }],
    caveats: ["static"],
    next: [
      { tool: "context", args: { target: "src/a.ts:f" } },
      { tool: "context", args: { target: "src/a.ts:f" } },
      { tool: "slice", args: { target: "src/a b.ts:g", mode: "forward", effects: true } },
    ],
    data: { n: 1 },
  };
}

describe("packets", () => {
  test("confidence label comes from the weakest provenance", () => {
    expect(confidenceOf([])).toBeNull();
    expect(confidenceOf([{ source: "type", confidence: 1 }, { source: "ast", confidence: 0.95 }])).toEqual({ label: "high", sources: ["ast", "type"], min: 0.95 });
    expect(confidenceOf(packet().evidence)?.label).toBe("medium");
    expect(confidenceOf([{ source: "ast", confidence: 0.3 }])?.label).toBe("low");
  });

  test("Next lines are exact, deduplicated commands for each surface", () => {
    const text = renderText(packet(), "cli");
    expect(text.split("\n").slice(-3)).toEqual(["Next:", "  skim context src/a.ts:f", "  skim slice 'src/a b.ts:g' --forward --effects"]);
    expect(renderStep({ tool: "callers", args: { target: "src/a.ts:f", depth: 3 } }, "mcp")).toBe('skim_trace {"mode":"callers","target":"src/a.ts:f","depth":3}');
    expect(renderStep({ tool: "index", args: {} }, "mcp")).toBeNull();
  });

  test("a budget compacts deterministically: prefixes first, then low-priority sections", () => {
    const p = packet();
    expect(renderText(p, "cli", 100_000)).toBe(renderText(p, "cli"));
    const mid = renderText(p, "cli", 700);
    expect(estimateTokens(mid)).toBeLessThanOrEqual(700);
    expect(mid).toContain("caveat: output compacted to fit a budget of 700 tokens");
    expect(mid).toContain("## A");
    expect(mid).toMatch(/\.\.\. \d+ lines omitted/);
    expect(renderText(p, "cli", 700)).toBe(mid);
    const tiny = renderText(p, "cli", 90);
    expect(estimateTokens(tiny)).toBeLessThanOrEqual(90);
    expect(tiny).not.toContain("## A");
    expect(tiny).toContain("## B");
    expect(tiny).toContain("## C");
    expect(tiny).toContain("... 1 sections omitted");
    expect(tiny).toContain("skim context src/a.ts:f");
    const minimal = renderText(p, "cli", 85);
    expect(minimal).toContain("## B");
    expect(minimal).not.toContain("## C");
  });

  test("the JSON envelope carries data, confidence, caveats and Next", () => {
    expect(envelope(packet(), "cli")).toEqual({
      title: "t",
      confidence: { label: "medium", sources: ["ast", "type"], min: 0.8 },
      caveats: ["static"],
      next: ["skim context src/a.ts:f", "skim slice 'src/a b.ts:g' --forward --effects"],
      data: { n: 1 },
    });
  });
});

describe("cli read commands", () => {
  const root = mkdtempSync(join(tmpdir(), "skim-output-"));
  cpSync(FIXTURE, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  afterAll(() => rmSync(root, { recursive: true, force: true }));
  const run = (...args: string[]) => {
    const r = Bun.spawnSync(["bun", CLI, ...args, "--root", root], { stdout: "pipe", stderr: "pipe" });
    return { code: r.exitCode, out: r.stdout.toString(), err: r.stderr.toString() };
  };

  test("guide prints the embedded guide", () => {
    const r = run("guide");
    expect(r.code).toBe(0);
    expect(r.out).toContain(GUIDE.trimEnd().split("\n").at(-1)!);
  });

  test("outline nests members under their class and marks entry points and effects", () => {
    const r = run("outline", "./src/clients/notify.ts");
    expect(r.code).toBe(0);
    expect(r.out).toMatch(/\nsrc\/clients\/notify\.ts:HttpNotifier {2}\[class, exported\]/);
    expect(r.out).toMatch(/\n {2}src\/clients\/notify\.ts:HttpNotifier\.notify {2}\[method, exported\].*effect: http-out post /);
    expect(run("outline", "src/missing.ts").code).toBe(2);
  });

  test("discover exits 1 with Try hints on zero matches; show reads comma lists", () => {
    const miss = run("discover", "zzqqxxyy");
    expect(miss.code).toBe(1);
    expect(miss.out).toContain("Try:");
    const shown = run("show", "src/db.ts:1-2,8", "--json");
    expect(shown.code).toBe(0);
    expect((JSON.parse(shown.out) as { data: { parts: { target: string }[] } }).data.parts.map((p) => p.target)).toEqual(["src/db.ts:1-2", "src/db.ts:8"]);
  });

  test("context of a line target includes the flow map and the statement slice", () => {
    const r = run("context", "src/consumers/payment.ts:10");
    expect(r.code).toBe(0);
    expect(r.out).toContain("# context of src/consumers/payment.ts:startPaymentConsumer.callback@8");
    expect(r.out).toContain("## Flow");
    expect(r.out).toMatch(/## Statement slice of src\/consumers\/payment\.ts:10/);
    expect(r.out).toContain("entry point: queue kafka:payments.captured (retryable)");
  });

  test("--budget bounds the text and --json returns the envelope", () => {
    const full = run("context", "src/routes/orders.ts:callback@9");
    const small = run("context", "src/routes/orders.ts:callback@9", "--budget", "200");
    expect(estimateTokens(small.out.trimEnd())).toBeLessThanOrEqual(200);
    expect(small.out.length).toBeLessThan(full.out.length);
    const json = JSON.parse(run("context", "src/routes/orders.ts:callback@9", "--json").out);
    expect(json.data.entryPoints).toEqual([{ kind: "http", detail: "POST /orders", retryable: false }]);
    expect(json.next).toContain("skim slice src/routes/orders.ts:callback@9 --forward --effects");
  });
});
