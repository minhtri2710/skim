import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { compare } from "../src/nav/compare.ts";
import { deps } from "../src/nav/deps.ts";
import { discover } from "../src/nav/discover.ts";
import { outline } from "../src/nav/outline.ts";
import { overview } from "../src/nav/overview.ts";
import { regionsOf } from "../src/nav/regions.ts";
import { parseShowTargets, show } from "../src/nav/show.ts";
import { Session } from "../src/ops.ts";
import { estimateTokens, renderText } from "../src/output/packet.ts";
import { TargetError } from "../src/slice/target.ts";
import { openDatabase } from "../src/store/db.ts";

const session = new Session(join(import.meta.dir, "fixtures", "poly"), openDatabase(":memory:"));
await session.refresh();
const titles = (p: { sections: { title: string }[] }) => p.sections.map((s) => s.title);

describe("outline of any file", () => {
  test("markdown headings skip front matter and fenced code; setext headings count", () => {
    const data = outline(session, "docs/guide.md").data;
    expect(data.format === "markdown" && data.headings.map((h) => [h.level, h.text, h.lines])).toEqual([
      [1, "Shop", "5-29"],
      [2, "Install", "9-16"],
      [2, "Payments", "18-24"],
      [3, "Retries", "22-24"],
      [2, "Operations", "26-29"],
    ]);
  });

  test("yaml keys to depth 2 with line ranges and value summaries", () => {
    const data = outline(session, "config/app.yaml").data;
    expect(data.format === "keys" && data.keys.map((k) => `${k.path}=${k.value}@${k.lines}`)).toEqual([
      "server={2 keys}@1-3",
      "server.port=8080@2-2",
      "server.host=0.0.0.0@3-3",
      "queues={2 keys}@4-7",
      "queues.payments={1 key}@5-6",
      "queues.orders=orders.created@7-7",
      "features=[2 items]@8-8",
    ]);
  });

  test("other text falls back to numbered lines; files outside the workspace are errors", () => {
    const p = outline(session, "go/go.mod");
    expect(p.data.format).toBe("text");
    expect(p.sections[0]!.lines[0]).toBe("1| module example.com/shop");
    expect(() => outline(session, "nope.md")).toThrow(TargetError);
  });
});

describe("show", () => {
  test("a markdown section runs to the next heading of the same level", () => {
    const p = show(session, "docs/guide.md:Payments");
    expect(p.data.parts).toEqual([{ target: "docs/guide.md:Payments", file: "docs/guide.md", start: 18, end: 24, kind: "heading" }]);
    expect(p.sections[0]!.lines.at(-1)).toBe("24| Providers retry failed deliveries.");
  });

  test("comma lists: ranges of one file, then a symbol of another file, then a yaml key", () => {
    const p = show(session, "py/app/db.py:3-4,8-9,py/app/ledger.py:total,config/app.yaml:queues.payments");
    expect(p.data.parts.map((x) => [x.target, x.start, x.end, x.kind])).toEqual([
      ["py/app/db.py:3-4", 3, 4, "lines"],
      ["py/app/db.py:8-9", 8, 9, "lines"],
      ["py/app/ledger.py:total", 5, 6, "symbol function"],
      ["config/app.yaml:queues.payments", 5, 6, "key"],
    ]);
    expect(p.sections[1]!.lines).toEqual(["8|     def save(self, order):", "9|         self._validate(order)"]);
  });

  test("commas inside <...> belong to one target", () => {
    expect(parseShowTargets("src/a.ts:Box<K, V>.get,src/b.ts:3-4,7", session).map((t) => [t.file, t.name ?? t.ranges])).toEqual([
      ["src/a.ts", "Box<K, V>.get"],
      ["src/b.ts", [{ start: 3, end: 4 }, { start: 7, end: 7 }]],
    ]);
    expect(() => parseShowTargets("3-4", session)).toThrow(TargetError);
  });

  test("a budget compacts long output and keeps the header and Next lines", () => {
    const p = show(session, "docs/guide.md");
    const text = renderText(p, "cli", 80);
    expect(estimateTokens(text)).toBeLessThanOrEqual(80);
    expect(text).toContain("caveat: output compacted to fit a budget of 80 tokens");
    expect(text).toMatch(/\.\.\. \d+ lines omitted/);
    expect(text).toContain("skim outline docs/guide.md");
  });
});

describe("discover", () => {
  test("text hits are classified: comments only, strings only, everything", async () => {
    const opts = { regex: false, scope: "" };
    const comments = await discover(session, "reconcile", { ...opts, in: "comments" });
    expect(comments.data.text.map((h) => [h.target, h.region])).toEqual([["py/app/ledger.py:1", "comment"]]);
    const all = await discover(session, "reconcile", { ...opts, in: "all" });
    expect(all.data.text.map((h) => [h.target, h.region])).toEqual([
      ["docs/guide.md:20", "text"],
      ["py/app/ledger.py:1", "comment"],
    ]);
    const strings = await discover(session, "ledger", { ...opts, scope: "py", in: "strings" });
    expect(strings.data.text.map((h) => h.target)).toEqual(["py/app/ledger.py:2"]);
    expect(strings.data.files).toEqual([]);
  });

  test("symbols first, then paths, then text; --scope narrows", async () => {
    const p = await discover(session, "store", { in: "all", regex: false, scope: "go" });
    expect(titles(p).map((t) => t.split(" ")[0])).toEqual(["Symbols", "Files", "Text"]);
    expect(p.data.symbols[0]!.target).toBe("go/store/store.go:Store");
    expect(p.data.files).toEqual(["go/store/store.go"]);
    expect(p.data.text.every((h) => h.file.startsWith("go/"))).toBe(true);
  });

  test("zero matches print Try hints, including a nearby symbol name", async () => {
    const p = await discover(session, "normalise", { in: "code", regex: false, scope: "" });
    expect(p.sections[0]!.lines).toContain("Try:");
    expect(p.sections[0]!.lines).toContain("  skim discover normalize   (similar symbol name)");
    await expect(discover(session, "(", { in: "all", regex: true, scope: "" })).rejects.toThrow(TargetError);
  });

  test("the TS scanner separates template text, substitutions, regexes and comments", async () => {
    const src = "const a = `x${b}y`; // note\nconst r = /\\/x/; n = a / 2;";
    const r = await regionsOf("a.ts", src);
    const at = (s: string) => r.kindAt(src.indexOf(s));
    expect([at("x${"), at("b}"), at("y`"), at("note"), at("/x/"), at("/ 2")]).toEqual(["string", "code", "string", "comment", "code", "code"]);
  });
});

describe("deps, overview and compare", () => {
  test("deps lists project imports, external modules and dependents", () => {
    const d = deps(session, "py/app/db.py").data;
    expect(d.imports).toEqual([]);
    expect(d.external.map((e) => e.module)).toEqual(["sqlite3"]);
    expect(d.dependents.map((e) => e.file)).toEqual(["py/app/service.py"]);
    expect(deps(session, "go/main.go").data.imports.map((e) => e.file)).toEqual(["go/store/store.go"]);
  });

  test("overview counts languages and lists entry points and effects", () => {
    const [p] = overview(session, "py").data.projects;
    expect(p!.languages).toEqual([{ language: "python", files: 9, depth: "syntax" }]);
    expect(p!.entryPoints.map((e) => e.detail)).toEqual(["GET /payments", "POST /webhooks/stripe", "celery:notify", "ALL /webhooks/refund"]);
    expect(p!.effects.map((e) => [e.kind, e.count, e.nonIdempotent])).toEqual([
      ["db-read", 1, 0],
      ["db-write", 3, 2],
      ["http-out", 1, 1],
    ]);
  });

  test("compare shows shared and distinct callers, callees and effects", () => {
    const d = compare(session, "py/hooks/stripe.py:stripe_webhook", "py/hooks/stripe.py:list_payments").data;
    expect([d.a.callees, d.b.callees, d.a.effects, d.b.effects]).toEqual([
      ["py/hooks/stripe.py:record_payment"],
      [],
      ["db-write insert payments"],
      ["db-read select payments (idempotent)"],
    ]);
  });
});
