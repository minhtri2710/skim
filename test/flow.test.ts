import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { context, Session, slice } from "../src/ops.ts";
import { runChecks } from "../src/rules/check.ts";
import { openDatabase } from "../src/store/db.ts";

// py/app.py: users -> find_user (f-string into cursor.execute), the same input through int() into count_users,
// and by_email -> UserRepo.by_email -> BaseRepo.run (inherited, 0.75). py/loose.py calls execute_raw by a name
// nothing binds: the call is not followed. go: Server.Item -> Repo.Find -> db.Exec with concatenation.
// java: @RequestParam -> UserService.rename -> StringBuilder -> jdbcTemplate.update.
const ROOT = join(import.meta.dir, "fixtures", "flow");
const session = new Session(ROOT, openDatabase(":memory:"));
await session.refresh();
const findings = (await runChecks(session.workspace, session.store)).filter((f) => f.ruleId.startsWith("taint:"));

interface Evidence {
  source: { text: string; at: string };
  steps: string[];
  path: { target: string; at: string }[];
  provenance: { source: string; confidence: number };
}
const evidenceAt = (file: string) => findings.find((f) => f.location.file === file)!.evidence as unknown as Evidence;

describe("taint across calls in Python, Go and Java", () => {
  test("flags each flow at its sink and only those: int() sanitizes, an unresolved call is not followed", () => {
    expect(findings.map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine}`).sort()).toEqual([
      "taint:sql-injection go/handler.go:14",
      "taint:sql-injection java/src/main/java/shop/UserService.java:17",
      "taint:sql-injection py/base.py:3",
      "taint:sql-injection py/repo.py:8",
    ]);
  });

  test("python: handler -> helper carries the source, the steps and the call path", () => {
    const e = evidenceAt("py/repo.py");
    expect(e.source).toEqual({ text: 'request.args.get("name")', at: "py/app.py:9" });
    expect(e.steps).toEqual(["name = ... (py/app.py:9)", "query = ... (py/repo.py:7)"]);
    expect(e.path).toEqual([
      { target: "py/app.py:users", at: "py/app.py:12" },
      { target: "py/repo.py:find_user", at: "py/repo.py:8" },
    ]);
    expect(e.provenance).toMatchObject({ source: "scope", confidence: 0.85 });
  });

  test("confidence is the weakest edge followed: an inherited method call is 0.75", () => {
    const e = evidenceAt("py/base.py");
    expect(e.path.map((p) => p.target)).toEqual(["py/app.py:by_email", "py/base.py:UserRepo.by_email", "py/base.py:BaseRepo.run"]);
    expect(e.provenance.confidence).toBe(0.75);
  });

  test("go: the receiver method gets the argument through its parameter", () => {
    const e = evidenceAt("go/handler.go");
    expect(e.source.at).toBe("go/handler.go:23");
    expect(e.path.map((p) => p.target)).toEqual(["go/handler.go:Server.Item", "go/handler.go:Repo.Find"]);
  });

  test("java: a Spring @RequestParam reaches JdbcTemplate.update through a StringBuilder", () => {
    const e = evidenceAt("java/src/main/java/shop/UserService.java");
    expect(e.source).toEqual({ text: "@RequestParam String name", at: "java/src/main/java/shop/UserController.java:16" });
    expect(e.steps).toContain("sql = ... (java/src/main/java/shop/UserService.java:16)");
  });
});

describe("statement slices and flow maps for tree-sitter languages", () => {
  test("python intra slice: parameter, data and sink", async () => {
    const data = (await slice(session, "py/repo.py:8", "intra", 0, false)).data as { slices: { lines: { startLine: number; reason: string }[]; inputs: string[] }[] };
    expect(data.slices[0]!.lines.map((l) => [l.startLine, l.reason])).toEqual([
      [5, "param"],
      [6, "data"],
      [7, "data"],
      [8, "sink"],
    ]);
    expect(data.slices[0]!.inputs).toEqual(["conn"]);
  });

  test("python intra slice: an early return is a guard of the later call", async () => {
    const data = (await slice(session, "py/app.py:12", "intra", 0, false)).data as { slices: { lines: { startLine: number; reason: string }[] }[] };
    expect(data.slices[0]!.lines.map((l) => [l.startLine, l.reason])).toEqual([
      [9, "data"],
      [10, "guard"],
      [11, "guard"],
      [12, "sink"],
    ]);
  });

  test("go intra slice: the loop and the if header that holds the call", async () => {
    const data = (await slice(session, "go/handler.go:25", "intra", 0, false)).data as { slices: { lines: { startLine: number; reason: string }[] }[] };
    expect(data.slices[0]!.lines.map((l) => [l.startLine, l.reason])).toEqual([
      [22, "param"],
      [23, "data"],
      [24, "control"],
      [25, "sink"],
    ]);
  });

  test("context flow maps of a Python and a Go function", async () => {
    const py = await context(session, "py/repo.py:find_user");
    expect(py.caveats.some((c) => c.includes("statement slices and flow maps cover"))).toBe(false);
    expect(py.data.flow.map((n) => [n.kind, n.startLine, n.depth])).toEqual([
      ["entry", 5, 0],
      ["action", 6, 1],
      ["action", 7, 1],
      ["action", 8, 1],
      ["return", 9, 1],
    ]);
    expect(py.data.flow[2]).toMatchObject({ reads: ["name"], writes: ["query"] });
    const go = await context(session, "go/handler.go:Server.Item");
    expect(go.data.flow.map((n) => [n.kind, n.startLine, n.depth])).toEqual([
      ["entry", 22, 0],
      ["action", 23, 1],
      ["loop", 24, 1],
      ["decision", 25, 2],
      ["action", 26, 3],
      ["action", 29, 1],
    ]);
    expect(go.data.flow[0]!.writes).toEqual(["s", "w", "r"]);
    expect(go.data.flow[3]).toMatchObject({ reads: ["err", "id", "s.repo"], calls: ["s.repo.Find"] });
  });

  test("java: a builder call writes its receiver", async () => {
    const flow = (await context(session, "java/src/main/java/shop/UserService.java:UserService.rename")).data.flow;
    expect(flow.find((n) => n.startLine === 16)).toMatchObject({ writes: ["sql"], reads: ["id", "name", "sql"] });
  });
});
