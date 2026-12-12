import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { context, Session, slice } from "../src/ops.ts";
import { runChecks } from "../src/rules/check.ts";
import { openDatabase } from "../src/store/db.ts";

// py/app.py: users -> find_user (f-string into cursor.execute), the same input through int() into count_users,
// and by_email -> UserRepo.by_email -> BaseRepo.run (inherited, 0.75). py/loose.py calls execute_raw by a name
// nothing binds: the call is not followed. go: Server.Item -> Repo.Find -> db.Exec with concatenation.
// java: @RequestParam -> UserService.rename -> StringBuilder -> jdbcTemplate.update. rs, cs, kt, rb, php: a request
// input reaches the repository's find query through a project call; the count call passes it through a numeric
// parse (parse, int.Parse, toInt, to_i, intval) and is not flagged. swift, scala, dart, c, cpp follow the same shape
// (Vapor, Play and Akka, shelf, main's argv, getenv) and each has a native input reaching a command or file sink
// whose second, numerically parsed use is not flagged.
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

describe("taint across calls in tree-sitter languages", () => {
  test("flags each flow at its sink and only those: numeric parses sanitize, an unresolved call is not followed", () => {
    expect(findings.map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine}`).sort()).toEqual([
      "taint:command-injection c/io.c:11",
      "taint:command-injection dart/bin/run.dart:5",
      "taint:command-injection scala/src/main/scala/shop/Run.scala:8",
      "taint:path-traversal cpp/src/io.cpp:8",
      "taint:path-traversal swift/Sources/App/Files.swift:11",
      "taint:sql-injection c/repo.c:10",
      "taint:sql-injection cpp/src/repo.hpp:9",
      "taint:sql-injection cs/Shop/UserRepo.cs:10",
      "taint:sql-injection dart/lib/user_repo.dart:10",
      "taint:sql-injection go/handler.go:14",
      "taint:sql-injection java/src/main/java/shop/UserService.java:17",
      "taint:sql-injection kt/src/main/kotlin/shop/UserRepo.kt:8",
      "taint:sql-injection kt/src/main/kotlin/shop/UserRepo.kt:8",
      "taint:sql-injection php/src/UserRepo.php:10",
      "taint:sql-injection py/base.py:3",
      "taint:sql-injection py/repo.py:8",
      "taint:sql-injection rb/app/models/user_repo.rb:4",
      "taint:sql-injection rs/src/main.rs:8",
      "taint:sql-injection scala/src/main/scala/shop/UserRepo.scala:8",
      "taint:sql-injection scala/src/main/scala/shop/UserRepo.scala:8",
      "taint:sql-injection swift/Sources/App/UserRepo.swift:12",
    ]);
  });

  test("swift, scala, dart, c and c++: the input, the call path to the sink and the native sources", () => {
    const at = (file: string) =>
      findings
        .filter((f) => f.location.file === file)
        .map((f) => {
          const e = f.evidence as unknown as Evidence;
          return [e.source.text, e.source.at, e.path.map((p) => p.target)];
        })
        .sort();
    expect(at("swift/Sources/App/UserRepo.swift")).toEqual([
      ['req.query["name"]', "swift/Sources/App/UserController.swift:11", ["swift/Sources/App/UserController.swift:UserController.find", "swift/Sources/App/UserRepo.swift:UserRepo.find"]],
    ]);
    expect(at("scala/src/main/scala/shop/UserRepo.scala")).toEqual([
      ['parameter("name")', "scala/src/main/scala/shop/UserController.scala:19", ["scala/src/main/scala/shop/UserController.scala:UserRoutes.users", "scala/src/main/scala/shop/UserRepo.scala:UserRepo.find"]],
      [
        'request.getQueryString("name").getOrElse("")',
        "scala/src/main/scala/shop/UserController.scala:8",
        ["scala/src/main/scala/shop/UserController.scala:UserController.find", "scala/src/main/scala/shop/UserRepo.scala:UserRepo.find"],
      ],
    ]);
    expect(at("dart/lib/user_repo.dart")).toEqual([
      ["request.url.queryParameters['name']", "dart/lib/user_controller.dart:11", ["dart/lib/user_controller.dart:UserController.find", "dart/lib/user_repo.dart:UserRepo.find"]],
    ]);
    // main's argv reaches repo_find, which repo.h declares and repo.c defines
    expect(at("c/repo.c")).toEqual([["char **argv", "c/main.c:4", ["c/main.c:main", "c/repo.c:repo_find"]]]);
    expect(at("cpp/src/repo.hpp")).toEqual([['std::getenv("USER_NAME")', "cpp/src/server.cpp:10", ["cpp/src/server.cpp:Server.handle", "cpp/src/repo.hpp:Repo.find"]]]);
    expect([at("c/io.c"), at("cpp/src/io.cpp"), at("dart/bin/run.dart"), at("scala/src/main/scala/shop/Run.scala"), at("swift/Sources/App/Files.swift")].map((f) => f.map((e) => e[0]))).toEqual([
      ["fgets(buf, sizeof(buf), stdin)"],
      ["std::cin"],
      ["stdin.readLineSync()"],
      ['request.getQueryString("q").get'],
      ['req.query["path"]'],
    ]);
  });

  test("rust, c#, kotlin, ruby and php: the framework input and the call path to the sink", () => {
    const at = (file: string) =>
      findings
        .filter((f) => f.location.file === file)
        .map((f) => {
          const e = f.evidence as unknown as Evidence;
          return [e.source.text, e.source.at, e.path.map((p) => p.target), e.provenance.confidence];
        });
    expect(at("rs/src/main.rs")).toEqual([["Query(params): Query<Params>", "rs/src/main.rs:18", ["rs/src/main.rs:users", "rs/src/main.rs:Repo.find"], 0.85]]);
    expect(at("cs/Shop/UserRepo.cs")).toEqual([
      ["[FromQuery] string name", "cs/Shop/UserController.cs:9", ["cs/Shop/UserController.cs:UserController.Find", "cs/Shop/UserRepo.cs:UserRepo.Find"], 0.85],
    ]);
    expect(at("kt/src/main/kotlin/shop/UserRepo.kt").sort()).toEqual([
      ["call.parameters[\"name\"]", "kt/src/main/kotlin/shop/UserController.kt:18", ["kt/src/main/kotlin/shop/UserController.kt:users", "kt/src/main/kotlin/shop/UserRepo.kt:UserRepo.find"], 0.85],
      ["name: String", "kt/src/main/kotlin/shop/UserController.kt:7", ["kt/src/main/kotlin/shop/UserController.kt:UserController.find", "kt/src/main/kotlin/shop/UserRepo.kt:UserRepo.find"], 0.85],
    ]);
    expect(at("rb/app/models/user_repo.rb")).toEqual([
      ["params[:name]", "rb/app/controllers/users_controller.rb:5", ["rb/app/controllers/users_controller.rb:UsersController.show", "rb/app/models/user_repo.rb:UserRepo.find"], 0.85],
    ]);
    expect(at("php/src/UserRepo.php")).toEqual([
      ["$_GET['name']", "php/src/UserController.php:11", ["php/src/UserController.php:UserController.show", "php/src/UserRepo.php:UserRepo.find"], 0.85],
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

  test("rust, c#, kotlin, ruby and php intra slices: an early return guards the call into the repository", async () => {
    const lines = async (at: string) =>
      ((await slice(session, at, "intra", 0, false)).data as { slices: { lines: { startLine: number; reason: string }[] }[] }).slices[0]!.lines.map((l) => [l.startLine, l.reason]);
    expect(await lines("rs/src/main.rs:25")).toEqual([
      [18, "param"],
      [19, "data"],
      [20, "guard"],
      [21, "guard"],
      [25, "sink"],
    ]);
    expect(await lines("cs/Shop/UserController.cs:17")).toEqual([
      [9, "param"],
      [11, "guard"],
      [13, "guard"],
      [17, "sink"],
    ]);
    expect(await lines("kt/src/main/kotlin/shop/UserController.kt:12")).toEqual([
      [7, "param"],
      [8, "guard"],
      [9, "guard"],
      [12, "sink"],
    ]);
    expect(await lines("rb/app/controllers/users_controller.rb:9")).toEqual([
      [5, "data"],
      [6, "guard"],
      [7, "data"],
      [9, "sink"],
    ]);
    expect(await lines("php/src/UserController.php:17")).toEqual([
      [11, "data"],
      [12, "guard"],
      [13, "guard"],
      [15, "data"],
      [17, "sink"],
    ]);
  });

  test("rust format strings read their named arguments; php and ruby flow maps name the request input", async () => {
    const rs = (await context(session, "rs/src/main.rs:Repo.find")).data.flow;
    expect(rs.map((n) => [n.kind, n.startLine, n.reads, n.writes])).toEqual([
      ["entry", 6, [], ["self", "name"]],
      ["action", 7, ["name"], ["sql"]],
      ["action", 8, ["sql"], []],
      ["return", 9, ["sql"], []],
    ]);
    const php = await context(session, "php/src/UserController.php:UserController.show");
    expect(php.caveats.some((c) => c.includes("statement slices and flow maps cover"))).toBe(false);
    expect(php.data.flow.find((n) => n.startLine === 16)).toMatchObject({ reads: ["$_GET", "$repo"], calls: ["$repo->count", "intval"] });
    const rb = (await context(session, "rb/app/controllers/users_controller.rb:UsersController.show")).data.flow;
    expect(rb.map((n) => [n.kind, n.startLine, n.depth])).toEqual([
      ["entry", 4, 0],
      ["action", 5, 1],
      ["decision", 6, 1],
      ["return", 6, 2],
      ["action", 7, 1],
      ["action", 8, 1],
      ["return", 9, 1],
    ]);
  });

  test("c# and kotlin flow maps: the guard, the numeric parse and the repository calls", async () => {
    const map = async (at: string) => (await context(session, at)).data.flow.map((n) => [n.kind, n.startLine, n.depth, n.reads, n.writes, n.calls]);
    expect(await map("cs/Shop/UserController.cs:UserController.Find")).toEqual([
      ["entry", 9, 0, [], ["name", "id"], []],
      ["decision", 11, 1, ["name"], [], []],
      ["return", 13, 2, [], [], []],
      ["action", 15, 1, ["id"], ["count"], ["int.Parse"]],
      ["action", 16, 1, ["count", "repo"], [], ["repo.Count"]],
      ["return", 17, 1, ["name", "repo"], [], ["repo.Find"]],
    ]);
    expect(await map("kt/src/main/kotlin/shop/UserController.kt:UserController.find")).toEqual([
      ["entry", 7, 0, [], ["name", "id"], []],
      ["decision", 8, 1, ["name"], [], ["name.isEmpty"]],
      ["return", 9, 2, [], [], []],
      ["action", 11, 1, ["id", "repo"], [], ["id.toInt", "repo.count"]],
      ["return", 12, 1, ["name", "repo"], [], ["repo.find"]],
    ]);
  });

  test("swift, scala, dart, c and c++ intra slices: an early return guards the call into the repository", async () => {
    const lines = async (at: string) =>
      ((await slice(session, at, "intra", 0, false)).data as { slices: { lines: { startLine: number; reason: string }[] }[] }).slices[0]!.lines.map((l) => [l.startLine, l.reason]);
    const guarded = [
      [10, "param"],
      [11, "data"],
      [12, "guard"],
      [13, "guard"],
      [16, "sink"],
    ];
    expect(await lines("swift/Sources/App/UserController.swift:16")).toEqual(guarded);
    expect(await lines("dart/lib/user_controller.dart:16")).toEqual(guarded);
    expect(await lines("scala/src/main/scala/shop/UserController.scala:13")).toEqual([
      [7, "param"],
      [8, "data"],
      [9, "guard"],
      [10, "guard"],
      [13, "sink"],
    ]);
    expect(await lines("c/main.c:10")).toEqual([
      [4, "param"],
      [5, "guard"],
      [6, "guard"],
      [8, "data"],
      [10, "sink"],
    ]);
    expect(await lines("cpp/src/server.cpp:16")).toEqual([
      [10, "data"],
      [11, "guard"],
      [12, "guard"],
      [14, "data"],
      [16, "sink"],
    ]);
  });

  test("swift, scala, dart, c and c++ flow maps: the guard, the numeric parse and the repository calls", async () => {
    const map = async (at: string) => (await context(session, at)).data.flow.map((n) => [n.kind, n.startLine, n.depth, n.reads, n.writes, n.calls]);
    const caveats = await context(session, "swift/Sources/App/UserController.swift:UserController.find");
    expect(caveats.caveats.some((c) => c.includes("statement slices and flow maps cover"))).toBe(false);
    expect(await map("swift/Sources/App/UserController.swift:UserController.find")).toEqual([
      ["entry", 10, 0, [], ["req"], []],
      ["action", 11, 1, ["req.query"], ["name"], []],
      ["decision", 12, 1, ["name.isEmpty"], [], []],
      ["return", 13, 2, [], [], []],
      ["action", 15, 1, ["repo", "req.query"], [], ["Int", "repo.count"]],
      ["return", 16, 1, ["name", "repo"], [], ["repo.find"]],
    ]);
    expect(await map("scala/src/main/scala/shop/UserRepo.scala:UserRepo.find")).toEqual([
      ["entry", 6, 0, [], ["name"], []],
      ["action", 7, 1, ["name"], ["sql"], []],
      ["action", 8, 1, ["conn", "sql"], [], ["conn.createStatement", "conn.createStatement().executeQuery"]],
      ["return", 9, 1, ["sql"], [], []],
    ]);
    expect(await map("dart/lib/user_controller.dart:UserController.find")).toEqual([
      ["entry", 10, 0, [], ["request"], []],
      ["action", 11, 1, ["request"], ["name"], []],
      ["decision", 12, 1, ["name"], [], []],
      ["return", 13, 2, ["Response"], [], ["Response.notFound"]],
      ["action", 15, 1, ["int", "repo", "request"], [], ["int.parse", "repo.count"]],
      ["return", 16, 1, ["Response", "name", "repo"], [], ["Response.ok", "repo.find"]],
    ]);
    expect(await map("c/repo.c:repo_find")).toEqual([
      ["entry", 7, 0, [], ["name"], []],
      ["action", 8, 1, [], [], []],
      ["action", 9, 1, ["name", "sql"], ["sql"], ["snprintf"]],
      ["action", 10, 1, ["db", "sql"], [], ["sqlite3_exec"]],
    ]);
    expect(await map("cpp/src/server.cpp:Server.handle")).toEqual([
      ["entry", 9, 0, [], [], []],
      ["action", 10, 1, [], ["raw"], ["std::getenv"]],
      ["decision", 11, 1, ["raw"], [], []],
      ["return", 12, 2, [], [], []],
      ["action", 14, 1, ["raw"], ["name"], []],
      ["action", 15, 1, ["repo_"], [], ["repo_.count", "std::getenv", "std::stoi"]],
      ["action", 16, 1, ["name", "repo_"], [], ["repo_.find"]],
    ]);
  });
});
