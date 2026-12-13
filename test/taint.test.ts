import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { runChecks } from "../src/rules/check.ts";
import { taintFindings } from "../src/rules/taint.ts";
import { loadStatementGrammars, SourceView } from "../src/slice/source.ts";
import { loadRulesConfig } from "../src/rules/config.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";
import { loadGrammars } from "../src/lang/treesitter.ts";
import { compileTaint } from "../src/rules/taint-catalog.ts";
import type { TaintHit } from "../src/slice/taint-model.ts";
import { SyntaxTaintAnalyzer, TREE_CACHE } from "../src/slice/taint-syntax.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const root = mkdtempSync(join(tmpdir(), "skim-taint-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

function write(file: string, text: string): void {
  mkdirSync(dirname(join(root, file)), { recursive: true });
  writeFileSync(join(root, file), text);
}

cpSync(FIXTURE, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
write(
  "src/routes/search.ts",
  `import { Router, type Request, type Response } from "express";
import { exec } from "child_process";
import { pool } from "../db";
import { findByName } from "../util/repo";

export const searchRouter = Router();

searchRouter.get("/search", async (req: Request, res: Response) => {
  const name = req.params.name;
  await pool.query(\`SELECT * FROM users WHERE name = '\${name}'\`);
  await pool.query("SELECT * FROM users WHERE name = $1", [name]);
  exec(\`grep \${req.body.pattern} /var/log/app.log\`);
  const limit = parseInt(req.body.limit, 10);
  await pool.query(\`SELECT * FROM users LIMIT \${limit}\`);
  await findByName(req.body.name);
  const allowed = ["asc", "desc"];
  const order = req.params.order;
  if (allowed.includes(order)) {
    await pool.query(\`SELECT * FROM users ORDER BY name \${order}\`);
  }
  res.json({});
});
`,
);
write(
  "src/util/repo.ts",
  `import { pool } from "../db";

export async function findByName(name: string) {
  return runQuery("SELECT * FROM users WHERE name = '" + name + "'");
}

async function runQuery(sql: string) {
  return pool.query(sql);
}
`,
);
write(
  "py/web.py",
  `from flask import Flask, request
import sqlite3

app = Flask(__name__)

@app.route("/users")
def users():
    name = request.args.get("name")
    cur = sqlite3.connect("app.db").cursor()
    cur.execute(f"SELECT * FROM users WHERE name = '{name}'")
    cur.execute("SELECT * FROM users WHERE name = ?", (name,))
    uid = int(request.args.get("id"))
    cur.execute(f"SELECT * FROM users WHERE id = {uid}")
    return "ok"
`,
);

write(
  "src/routes/misc.ts",
  `import { Router, type Request, type Response } from "express";

export const miscRouter = Router();
declare const el: { innerHTML: string };

miscRouter.post("/misc", async (req: Request, res: Response) => {
  eval(req.body.code);
  el.innerHTML = "<b>" + req.body.html + "</b>";
  await fetch("https://api.example.com/" + req.body.id);
  await fetch(req.body.url);
  res.json({});
});

class Controller {
  create(@Body() dto: { sql: string }) {
    return eval(dto.sql);
  }
}
declare function Body(): ParameterDecorator;
export const c = Controller;
`,
);
write(
  "go/handler.go",
  `package main

import (
\t"database/sql"
\t"net/http"
\t"os/exec"
\t"strconv"
)

func handle(w http.ResponseWriter, r *http.Request, db *sql.DB) {
\tid := r.URL.Query().Get("id")
\tdb.Query("SELECT * FROM t WHERE id = " + id)
\tdb.Query("SELECT * FROM t WHERE id = $1", id)
\tn, _ := strconv.Atoi(id)
\tdb.Query("SELECT * FROM t LIMIT " + strconv.Itoa(n))
\texec.Command("sh", "-c", r.FormValue("cmd"))
}
`,
);
write(
  "java/Api.java",
  `package demo;

public class Api {
    @PostMapping("/q")
    public Object q(@RequestParam String name, Statement st) throws Exception {
        st.executeQuery("SELECT * FROM t WHERE name = '" + name + "'");
        return null;
    }
}
`,
);
write(
  "src/routes/files.ts",
  `import { Router, type Request, type Response } from "express";

export const filesRouter = Router();
declare function request(url: string): Promise<{ headers: { location: string } }>;

filesRouter.get("/files/:name", async (req: Request, res: Response) => {
  res.sendFile(req.params.name, { root: "/srv/files" });
  res.sendFile(req.params.name);
  await fetch((await request("https://api.example.com/")).headers.location);
});
`,
);
write(
  "py/views.py",
  `from django.shortcuts import redirect
from django.urls import reverse

def go(request):
    if request.GET.get("next"):
        return redirect(request.GET["next"])
    return redirect(reverse("details", args=[request.GET["code"]]))
`,
);
write(
  "py/load.py",
  `import yaml
from flask import request

def load():
    data = request.get_data()
    yaml.load(data)
    yaml.load(data, Loader=yaml.SafeLoader)
`,
);

const store = openDatabase(":memory:");
await indexAt(root, store);
const findings = (await runChecks(loadWorkspace(root), store)).filter((f) => f.ruleId.startsWith("taint:"));
const at = (f: FindingFact) => `${f.ruleId} ${f.location.file}:${f.location.startLine}`;

describe("taint", () => {
  // files.ts: sendFile with a root option is confined to it; a response header of an outbound call is not request input.
  // views.py: reverse() builds a path of this app from a route name.
  test("flags injections and only them: parameterized, parseInt-sanitized and allowlisted values are safe", () => {
    expect(findings.map(at).sort()).toEqual([
      "taint:code-injection src/routes/misc.ts:16",
      "taint:code-injection src/routes/misc.ts:7",
      "taint:command-injection go/handler.go:16",
      "taint:command-injection src/routes/search.ts:12",
      "taint:deserialization py/load.py:6",
      "taint:open-redirect py/views.py:6",
      "taint:path-traversal src/routes/files.ts:8",
      "taint:sql-injection go/handler.go:12",
      "taint:sql-injection java/Api.java:6",
      "taint:sql-injection py/web.py:10",
      "taint:sql-injection src/routes/search.ts:10",
      "taint:sql-injection src/util/repo.ts:8",
      "taint:ssrf src/routes/misc.ts:10",
      "taint:xss src/routes/misc.ts:8",
    ]);
  });

  test("a cross-function flow carries the source, the steps and the call path handler -> helper -> query", () => {
    const f = findings.find((x) => x.location.file === "src/util/repo.ts")!;
    const e = f.evidence as { source: { text: string; at: string }; path: { target: string; at: string }[]; provenance: { source: string } };
    expect(e.source).toEqual({ text: "req.body.name", at: "src/routes/search.ts:15" });
    expect(e.path).toEqual([
      { target: "src/routes/search.ts:callback@8", at: "src/routes/search.ts:15" },
      { target: "src/util/repo.ts:findByName", at: "src/util/repo.ts:4" },
      { target: "src/util/repo.ts:runQuery", at: "src/util/repo.ts:8" },
    ]);
    expect(e.provenance.source).toBe("type");
  });

  test("python flows carry scope provenance and their caveat", () => {
    const f = findings.find((x) => x.location.file === "py/web.py")!;
    const e = f.evidence as { provenance: { source: string; confidence: number; detail: string }; source: { at: string } };
    expect(e.provenance).toMatchObject({ source: "scope", confidence: 0.85 });
    expect(e.provenance.detail).toContain("calls followed along resolved edges");
    expect(e.source.at).toBe("py/web.py:8");
  });

  test("finding ids are stable across runs", async () => {
    const again = (await runChecks(loadWorkspace(root), store)).filter((f) => f.ruleId.startsWith("taint:"));
    expect(again.map((f) => f.id).sort()).toEqual(findings.map((f) => f.id).sort());
  });

  test("custom yaml rules add sources, sinks and sanitizers through the same engine", async () => {
    write(
      "src/util/audit.ts",
      `import { pool } from "../db";
declare function readTicket(): string;
declare function cleanTicket(s: string): string;
declare function audit(line: string): void;
export function record() {
  audit(readTicket());
  audit(cleanTicket(readTicket()));
  void pool;
}
`,
    );
    write(
      ".skim-rules.yaml",
      `taint:
  - id: audit-log
    severity: warning
    sources: [{ pattern: "^readTicket$" }]
    sinks: [{ pattern: "^audit$", arg: 0 }]
    sanitizers: [{ pattern: "^cleanTicket$" }]
`,
    );
    expect(loadRulesConfig(root).taint[0]!.id).toBe("audit-log");
    const s = openDatabase(":memory:");
    await indexAt(root, s);
    const custom = (await runChecks(loadWorkspace(root), s)).filter((f) => f.ruleId === "taint:audit-log");
    expect(custom.map((f) => [f.location.startLine, f.severity])).toEqual([[6, "warning"]]);
  });
});

describe("tree cache of the syntax taint analyzer", () => {
  test("holds at most TREE_CACHE trees and still follows a flow into a helper parsed before the evictions", async () => {
    const dir = mkdtempSync(join(tmpdir(), "skim-taint-lru-"));
    try {
      const n = TREE_CACHE + 8;
      const lines = ["from flask import Flask, request", "from .repo import find_user", ...Array.from({ length: n }, (_, i) => `from .m${i} import f${i}`), "app = Flask(__name__)", ""];
      // the handler calls every module first, so the helper's tree is evicted before the sink call is followed
      lines.push('@app.route("/u")', "def users():", ...Array.from({ length: n }, (_, i) => `    f${i}(1)`), '    return find_user(request.args.get("name"))', "");
      mkdirSync(join(dir, "py"), { recursive: true });
      writeFileSync(join(dir, "py/__init__.py"), "");
      writeFileSync(join(dir, "py/app.py"), lines.join("\n"));
      writeFileSync(join(dir, "py/repo.py"), 'def find_user(name):\n    cursor.execute(f"SELECT * FROM u WHERE n = \'{name}\'")\n');
      for (let i = 0; i < n; i++) writeFileSync(join(dir, `py/m${i}.py`), `def f${i}(x):\n    return x + ${i}\n`);
      const store = openDatabase(":memory:");
      await indexAt(dir, store);
      const ws = loadWorkspace(dir);
      const files = store.listFiles().filter((f) => f.language === "python");
      const sites = { at: (file: string, line: number) => store.listEdges("calls").filter((e) => e.provenance.file === file && e.provenance.startLine === line), symbol: (id: string) => store.getSymbol(id) ?? undefined };
      const hits: TaintHit[] = [];
      const analyzer = new SyntaxTaintAnalyzer(compileTaint(ws.config), await loadGrammars(["python"]), sites, (f) => readFileSync(join(dir, f), "utf8"));
      for (const f of files) {
        hits.push(...analyzer.analyzeFile(f.path, "python"));
        expect(analyzer.cached).toBeLessThanOrEqual(TREE_CACHE);
      }
      // repo.py was parsed again after its eviction
      expect(analyzer.parses).toBeGreaterThan(files.length);
      analyzer.dispose();
      expect(analyzer.cached).toBe(0);
      expect(hits.map((h) => `${h.rule} ${h.sink.file}:${h.sink.startLine} from ${h.trace.source.at}`)).toEqual([`sql-injection py/repo.py:2 from py/app.py:${lines.length - 1}`]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("syntax taint: paths, constants, collections and argument vectors", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-taint-flow-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const put = (file: string, text: string) => {
    mkdirSync(dirname(join(dir, file)), { recursive: true });
    writeFileSync(join(dir, file), text);
  };
  const lines = (text: string, marker: string) => text.split("\n").flatMap((l, i) => (l.includes(marker) ? [i + 1] : []));
  const java = [
    "package app;",
    "",
    "import javax.servlet.http.HttpServletRequest;",
    "import javax.servlet.http.HttpServletResponse;",
    "",
    "public class Web {",
    "    public void handle(HttpServletRequest request, HttpServletResponse response, java.sql.Statement st) throws Exception {",
    "        String p = request.getParameter(\"q\");",
    "        if (p == null) p = \"\";",
    "        st.execute(\"SELECT \" + p); // FLAG sql",
    "        int n = 3;",
    "        String a = (2 * 5) + n > 10 ? \"fixed\" : p;",
    "        st.execute(\"SELECT \" + a); // SAFE ternary",
    "        String b = \"fixed\";",
    "        if ((7 * 6) - n > 100) b = p;",
    "        st.execute(\"SELECT \" + b); // SAFE if",
    "        char c = \"XYZ\".charAt(1);",
    "        String d;",
    "        switch (c) {",
    "            case 'X': d = p; break;",
    "            case 'Y': d = \"fixed\"; break;",
    "            default: d = p;",
    "        }",
    "        st.execute(\"SELECT \" + d); // SAFE switch",
    "        java.util.List<String> l = new java.util.ArrayList<String>();",
    "        l.add(\"one\");",
    "        l.add(p);",
    "        l.add(\"three\");",
    "        l.remove(0);",
    "        st.execute(l.get(1)); // SAFE list",
    "        st.execute(l.get(0)); // FLAG list",
    "        java.util.HashMap<String, Object> m = new java.util.HashMap<String, Object>();",
    "        m.put(\"k1\", \"fixed\");",
    "        m.put(\"k2\", p);",
    "        st.execute((String) m.get(\"k1\")); // SAFE map",
    "        st.execute((String) m.get(\"k2\")); // FLAG map",
    "        StringBuilder sb = new StringBuilder();",
    "        sb.append(\"SELECT \").append(p);",
    "        st.execute(sb.toString()); // FLAG builder",
    "        Runtime r = Runtime.getRuntime();",
    "        r.exec(\"ls \" + p); // FLAG command",
    "        r.exec(new String[] {\"sh\", \"-c\", \"ls \" + p}); // FLAG shell",
    "        r.exec(new String[] {\"ls\", p}); // SAFE argv",
    "        Runtime.getRuntime().exec(new String[] {\"/bin/sh\", \"-c\", p}); // FLAG inline",
    "        java.util.List<String> argv = new java.util.ArrayList<String>();",
    "        argv.add(\"bash\");",
    "        argv.add(\"-c\");",
    "        argv.add(p);",
    "        new ProcessBuilder(argv).start(); // FLAG builder-shell",
    "        new java.io.File(p).delete(); // FLAG path",
    "        response.getWriter().println(p); // FLAG xss",
    "        response.getWriter().println(org.springframework.web.util.HtmlUtils.htmlEscape(p)); // SAFE escaped",
    "    }",
    "}",
    "",
  ].join("\n");
  const go = [
    "package main",
    "",
    "import (",
    "\t\"net/http\"",
    "\t\"os/exec\"",
    ")",
    "",
    "func run(w http.ResponseWriter, r *http.Request) {",
    "\tname := r.FormValue(\"name\")",
    "\texec.Command(\"git\", \"log\", name) // SAFE argv",
    "\texec.Command(\"sh\", \"-c\", \"git log \"+name) // FLAG shell",
    "\texec.Command(name) // FLAG program",
    "\targs := []string{\"/bin/bash\", \"-c\"}",
    "\targs = append(args, name)",
    "\texec.Command(args[0], args[1:]...) // FLAG spread",
    "}",
    "",
  ].join("\n");
  const py = [
    "import subprocess",
    "from flask import request",
    "",
    "def view(cursor):",
    "    q = request.args.get(\"q\")",
    "    mode = 2",
    "    sql = \"SELECT 1\" if mode * 3 > 5 else q",
    "    cursor.execute(sql)  # SAFE conditional",
    "    if mode == 1:",
    "        sql = q",
    "    elif mode == 2:",
    "        sql = \"SELECT 2\"",
    "    else:",
    "        sql = q",
    "    cursor.execute(sql)  # SAFE elif",
    "    d = {\"a\": \"SELECT 3\", \"b\": q}",
    "    cursor.execute(d[\"a\"])  # SAFE dict",
    "    cursor.execute(d[\"b\"])  # FLAG dict",
    "",
  ].join("\n");

  test("flags the tainted paths and elements and only them", async () => {
    put("app/Web.java", java);
    put("cmd/main.go", go);
    put("py/view.py", py);
    const store = openDatabase(":memory:");
    await indexAt(dir, store);
    const got = (await runChecks(loadWorkspace(dir), store))
      .filter((f) => f.ruleId.startsWith("taint:"))
      .map((f) => `${f.location.file}:${f.location.startLine}`)
      .sort();
    const expected = [
      ...lines(java, "// FLAG").map((l) => `app/Web.java:${l}`),
      ...lines(go, "// FLAG").map((l) => `cmd/main.go:${l}`),
      ...lines(py, "# FLAG").map((l) => `py/view.py:${l}`),
    ].sort();
    expect(got).toEqual(expected);
  });
});

describe("taint per field and property", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-taint-fields-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  // each sink line is marked FLAG (the tainted field reaches it) or SAFE (a sibling field, or a clean constructor argument)
  const files: Record<string, string> = {
    "package.json": '{"name":"f","private":true,"dependencies":{"express":"4","pg":"8"}}',
    "src/app.ts": [
      'import express from "express";',
      'import { Pool } from "pg";',
      "const pool = new Pool();",
      "const app = express();",
      "class Repo {",
      "  constructor(private name: string, private limit: string) {}",
      '  find() { return pool.query("SELECT * FROM u WHERE n = " + this.name); } // FLAG',
      '  page() { return pool.query("SELECT * FROM u LIMIT " + this.limit); } // SAFE',
      "}",
      'app.get("/a", (req, res) => {',
      '  const q = { name: req.query.name as string, sort: "asc" };',
      '  pool.query("SELECT * FROM u ORDER BY " + q.sort); // SAFE',
      '  pool.query("SELECT * FROM u WHERE n = " + q.name); // FLAG',
      "  const { name, sort } = q;",
      '  pool.query("SELECT * FROM u ORDER BY " + sort); // SAFE',
      '  pool.query("SELECT * FROM u WHERE n = " + name); // FLAG',
      '  const o = { ...q, sort: "desc" };',
      '  pool.query("SELECT * FROM u ORDER BY " + o.sort); // SAFE',
      '  pool.query("SELECT * FROM u WHERE n = " + o.name); // FLAG',
      '  const r = new Repo(req.query.name as string, "10");',
      "  r.find();",
      "  r.page();",
      '  res.send("ok");',
      "});",
    ].join("\n"),
    "py/app.py": [
      "from flask import Flask, request",
      "import sqlite3",
      "app = Flask(__name__)",
      'cur = sqlite3.connect("a").cursor()',
      "class Repo:",
      "    def __init__(self, name, limit):",
      "        self.name = name",
      "        self.limit = limit",
      "    def find(self):",
      '        cur.execute("SELECT * FROM u WHERE n = " + self.name)  # FLAG',
      "    def page(self):",
      '        cur.execute("SELECT * FROM u LIMIT " + self.limit)  # SAFE',
      "class Holder:",
      "    pass",
      '@app.route("/a")',
      "def a():",
      '    r = Repo(request.args.get("name"), "10")',
      "    r.find()",
      "    r.page()",
      "    h = Holder()",
      '    h.name = request.args.get("name")',
      '    h.sort = "asc"',
      '    cur.execute("SELECT * FROM u ORDER BY " + h.sort)  # SAFE',
      '    cur.execute("SELECT * FROM u WHERE n = " + h.name)  # FLAG',
      '    return "ok"',
    ].join("\n"),
    "java/src/main/java/a/Repo.java": [
      "package a;",
      "import org.springframework.jdbc.core.JdbcTemplate;",
      "class Repo {",
      "  private final JdbcTemplate jdbc;",
      "  private final String name;",
      "  private final String limit;",
      "  Repo(JdbcTemplate jdbc, String name, String limit) { this.jdbc = jdbc; this.name = name; this.limit = limit; }",
      '  void find() { jdbc.update("DELETE FROM u WHERE n = " + name); } // FLAG',
      '  void page() { jdbc.update("DELETE FROM u LIMIT " + this.limit); } // SAFE',
      "}",
    ].join("\n"),
    "java/src/main/java/a/Ctl.java": [
      "package a;",
      "import org.springframework.jdbc.core.JdbcTemplate;",
      "import org.springframework.web.bind.annotation.RequestParam;",
      "class Ctl {",
      "  JdbcTemplate jdbc;",
      "  void h(@RequestParam String name) {",
      '    Repo r = new Repo(jdbc, name, "10");',
      "    r.find();",
      "    r.page();",
      "  }",
      "}",
    ].join("\n"),
    "go/go.mod": "module shop\n\ngo 1.21\n",
    "go/h.go": [
      "package shop",
      'import ("database/sql"; "net/http")',
      "type Q struct { Name string; Sort string }",
      "type Repo struct { db *sql.DB; name string }",
      "func (r *Repo) SetName(n string) { r.name = n }",
      'func (r *Repo) Find() { r.db.Exec("SELECT * FROM u WHERE n = " + r.name) } // FLAG',
      "func H(w http.ResponseWriter, r *http.Request, db *sql.DB) {",
      '\tq := Q{Name: r.URL.Query().Get("name"), Sort: "asc"}',
      '\tdb.Exec("SELECT * FROM u ORDER BY " + q.Sort) // SAFE',
      '\tdb.Exec("SELECT * FROM u WHERE n = " + q.Name) // FLAG',
      "\trp := &Repo{db: db}",
      "\trp.Find()",
      '\trp.SetName(r.URL.Query().Get("name"))',
      "\trp.Find()",
      "}",
    ].join("\n"),
    "rs/Cargo.toml": '[package]\nname = "shop"\nversion = "0.1.0"\nedition = "2021"\n',
    "rs/src/main.rs": [
      "use axum::extract::Query;",
      "struct P { name: String, sort: String }",
      "fn users(Query(params): Query<Params>) {",
      '    let p = P { name: params.name, sort: String::from("asc") };',
      '    sqlx::query(&format!("SELECT * FROM u ORDER BY {}", p.sort)); // SAFE',
      '    sqlx::query(&format!("SELECT * FROM u WHERE n = {}", p.name)); // FLAG',
      "    let P { name, sort } = p;",
      '    sqlx::query(&format!("SELECT * FROM u ORDER BY {}", sort)); // SAFE',
      '    sqlx::query(&format!("SELECT * FROM u WHERE n = {}", name)); // FLAG',
      "}",
    ].join("\n"),
    "kt/src/main/kotlin/shop/Repo.kt": [
      "package shop",
      "import java.sql.Connection",
      "class Repo(private val conn: Connection, private val name: String, private val limit: String) {",
      '    fun find() { conn.createStatement().executeQuery("SELECT * FROM u WHERE n = $name") } // FLAG',
      '    fun page() { conn.createStatement().executeQuery("SELECT * FROM u LIMIT " + this.limit) } // SAFE',
      "}",
    ].join("\n"),
    "kt/src/main/kotlin/shop/Ctl.kt": [
      "package shop",
      "import java.sql.Connection",
      "import org.springframework.web.bind.annotation.RequestParam",
      "class Ctl(private val conn: Connection) {",
      '    fun h(@RequestParam name: String) { val r = Repo(conn, name, "10"); r.find(); r.page() }',
      "}",
    ].join("\n"),
    "rb/app/models/repo.rb": [
      "class Repo",
      "  def initialize(name, limit)",
      "    @name = name",
      "    @limit = limit",
      "  end",
      "  def find",
      '    User.find_by_sql("SELECT * FROM u WHERE n = #{@name}") # FLAG',
      "  end",
      "  def page",
      '    User.find_by_sql("SELECT * FROM u LIMIT #{@limit}") # SAFE',
      "  end",
      "end",
    ].join("\n"),
    "rb/app/controllers/c_controller.rb": ['require_relative "../models/repo"', "class CController", "  def show", '    r = Repo.new(params[:name], "10")', "    r.find", "    r.page", "  end", "end"].join("\n"),
    "php/src/Repo.php": [
      "<?php",
      "namespace App;",
      "class Repo {",
      "    public function __construct(private $name, private $limit) {}",
      '    public function find() { return mysqli_query($this->db, "SELECT * FROM u WHERE n = " . $this->name); } // FLAG',
      '    public function page() { return mysqli_query($this->db, "SELECT * FROM u LIMIT " . $this->limit); } // SAFE',
      "}",
    ].join("\n"),
    "php/src/C.php": ["<?php", "namespace App;", "require_once __DIR__ . '/Repo.php';", "class C {", '    public function show() { $r = new Repo($_GET["name"], "10"); $r->find(); $r->page(); }', "}"].join("\n"),
    "cs/Shop/Repo.cs": [
      "using Microsoft.Data.SqlClient;",
      "namespace Shop;",
      "public class Repo {",
      "    public string Name { get; set; }",
      "    public string Limit { get; set; }",
      '    public void Find() { var c = new SqlCommand("SELECT * FROM u WHERE n = " + Name); } // FLAG',
      '    public void Page() { var c = new SqlCommand("SELECT * FROM u LIMIT " + this.Limit); } // SAFE',
      "}",
    ].join("\n"),
    "cs/Shop/C.cs": [
      "using Microsoft.AspNetCore.Mvc;",
      "namespace Shop;",
      "public class C {",
      '    public void Show([FromQuery] string name) { var r = new Repo { Name = name, Limit = "10" }; r.Find(); r.Page(); }',
      "}",
    ].join("\n"),
  };

  test("a tainted field reaches its sinks; sibling fields and clean constructor arguments stay clean", async () => {
    for (const [file, text] of Object.entries(files)) {
      mkdirSync(dirname(join(dir, file)), { recursive: true });
      writeFileSync(join(dir, file), text);
    }
    const store = openDatabase(":memory:");
    await indexAt(dir, store);
    const got = (await runChecks(loadWorkspace(dir), store))
      .filter((f) => f.ruleId.startsWith("taint:"))
      .map((f) => `${f.location.file}:${f.location.startLine}`)
      .sort();
    const marked = (marker: RegExp) =>
      Object.entries(files)
        .flatMap(([file, text]) => text.split("\n").flatMap((l, i) => (marker.test(l) ? [`${file}:${i + 1}`] : [])))
        .sort();
    expect(got).toEqual(marked(/(\/\/|#) FLAG$/));
    expect(marked(/(\/\/|#) SAFE$/).filter((s) => got.includes(s))).toEqual([]);
  });
});

describe("taint prefilter: only functions that may run a source are analyzed", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-taint-reach-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const put = (base: string, files: Record<string, string>) => {
    for (const [file, text] of Object.entries(files)) {
      mkdirSync(dirname(join(base, file)), { recursive: true });
      writeFileSync(join(base, file), text);
    }
  };
  const run = 'import { exec } from "child_process";\nexport function run(cmd: string) {\n  exec(cmd);\n}\n';

  test("a source passed A -> B -> C, and a source read in a callee of another file, still reach the sink", async () => {
    const root = join(dir, "flow");
    put(root, {
      "package.json": '{"name":"r","private":true,"dependencies":{"express":"4"}}',
      "src/a.ts": 'import express from "express";\nimport { forward } from "./b";\nconst app = express();\napp.post("/a", (req, res) => {\n  forward(req.body.cmd);\n  res.send("ok");\n});\n',
      "src/b.ts": 'import { run } from "./c";\nexport function forward(x: string) {\n  run(x);\n}\n',
      "src/c.ts": run,
      "src/d.ts": 'import express from "express";\nimport { run } from "./c";\nimport { readCmd } from "./e";\nconst app = express();\napp.post("/d", (req, res) => {\n  run(readCmd(req));\n  res.send("ok");\n});\n',
      "src/e.ts": 'export function readCmd(req: { body: { cmd: string } }) {\n  return req.body.cmd;\n}\n',
    });
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const got = (await runChecks(loadWorkspace(root), store)).filter((f) => f.ruleId === "taint:command-injection");
    expect(got.map((f) => [`${f.location.file}:${f.location.startLine}`, (f.evidence as { source: { at: string } }).source.at]).sort()).toEqual([
      ["src/c.ts:3", "src/a.ts:5"],
      ["src/c.ts:3", "src/e.ts:2"],
    ]);
  });

  test("files no source reaches are settled without a compiler program", async () => {
    const root = join(dir, "none");
    put(root, { "src/c.ts": run, "src/f.ts": 'import { run } from "./c";\nexport function idle(cmd: string) {\n  run(cmd);\n}\n' });
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const ws = loadWorkspace(root);
    const source = new SourceView(ws, await loadStatementGrammars());
    let loads = 0;
    const loaded = source.loaded.bind(source);
    source.loaded = (file) => {
      loads++;
      return loaded(file);
    };
    const result = await taintFindings(ws, store, source, ws.config);
    expect([result.findings.length, [...result.analyzed].sort(), loads]).toEqual([0, ["src/c.ts", "src/f.ts"], 0]);
  });
});

describe("open redirect", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-taint-redirect-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  // FLAG: the request picks the target's origin; SAFE: a path of this app, a host pinned to a constant, or a stored record
  const app = [
    'import express from "express";',
    'import { Share } from "orm-lite";',
    "const app = express();",
    'app.get("/r", (req, res) => {',
    "  const id = req.query.id as string;",
    '  res.redirect("/items/" + id); // SAFE',
    "  res.redirect(`/s/${id}`); // SAFE",
    "  res.redirect(req.query.next as string); // FLAG",
    '  res.redirect("//" + id); // FLAG',
    '  res.redirect("/" + id); // FLAG',
    "  res.redirect(`https://${req.headers.host}/x`); // FLAG",
    '  if (req.headers.host === "example.com") {',
    "    res.redirect(`https://www.${req.headers.host}/`); // SAFE",
    "  }",
    '  if (id !== "home") return;',
    '  res.redirect("https:" + id); // SAFE',
    "});",
    'app.get("/s/:id", async (req, res) => {',
    "  const share = await Share.findOne({ where: { id: req.params.id } });",
    "  res.redirect(share.url); // SAFE",
    "});",
  ].join("\n");

  test("flags request-chosen targets; same-app paths, pinned hosts and looked-up records stay clean", async () => {
    mkdirSync(join(dir, "src"), { recursive: true });
    writeFileSync(join(dir, "package.json"), '{"name":"o","private":true,"dependencies":{"express":"4","orm-lite":"1"}}');
    writeFileSync(join(dir, "src/app.ts"), app);
    const store = openDatabase(":memory:");
    await indexAt(dir, store);
    const got = (await runChecks(loadWorkspace(dir), store)).filter((f) => f.ruleId === "taint:open-redirect").map((f) => f.location.startLine).sort((a, b) => a - b);
    const marked = (m: string) => app.split("\n").flatMap((l, i) => (l.endsWith(m) ? [i + 1] : []));
    expect(got).toEqual(marked("// FLAG"));
  });
});

describe("TS taint through callbacks, branches and reused runs", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-taint-cb-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  // each sink line is marked FLAG (tainted input reaches it) or SAFE
  const files: Record<string, string> = {
    "package.json": '{"name":"cb","private":true,"dependencies":{"express":"4","escape-html":"1"}}',
    "src/app.ts": [
      'import express from "express";',
      'import { exec } from "child_process";',
      'import escape from "escape-html";',
      'import { d1, mid, run } from "./deep";',
      "declare const el: { innerHTML: string };",
      "const app = express();",
      'app.post("/cb", (req, res) => {',
      "  const names: string[] = req.body.names;",
      '  names.forEach((n) => exec("ls " + n)); // FLAG',
      '  const cmds = names.map((n) => "echo " + n);',
      '  exec(cmds.join(" ")); // FLAG',
      "  const ids = names.map(Number);",
      '  exec("kill " + ids.join(" ")); // SAFE',
      "  const nums = names.map((n) => parseInt(n, 10));",
      '  exec("kill " + nums.join(" ")); // SAFE',
      '  el.innerHTML = names.map(escape).join(""); // SAFE',
      '  el.innerHTML = names.filter((n) => n.length > 2).join(""); // FLAG',
      "  Promise.resolve(req.body.cmd).then((c) => exec(c)); // FLAG",
      "  Promise.resolve(req.body.cmd).catch((err) => exec(String(err))); // SAFE",
      '  res.send("ok");',
      "});",
      'app.post("/if", (req, res) => {',
      "  let a = req.body.a;",
      "  if (req.body.flag) {",
      '    a = "fixed";',
      "  } else {",
      "    exec(a); // FLAG",
      "  }",
      "  let b = req.body.b;",
      '  if (req.body.flag) b = "fixed";',
      "  exec(b); // FLAG",
      '  let c = "safe";',
      "  if (req.body.flag) {",
      "    c = req.body.c;",
      "    exec(c); // FLAG",
      "    return;",
      "  }",
      "  exec(c); // SAFE",
      '  res.send("ok");',
      "});",
      'app.post("/switch", (req, res) => {',
      "  let e = req.body.e;",
      "  switch (req.body.kind) {",
      '    case "a":',
      '      e = "fixed";',
      "      break;",
      '    case "b":',
      "      exec(e); // FLAG",
      "      break;",
      "  }",
      '  let g = "safe";',
      "  switch (req.body.kind) {",
      '    case "a":',
      "      g = req.body.g;",
      "      exec(g); // FLAG",
      "      return;",
      "    default:",
      "      exec(g); // SAFE",
      "  }",
      "  exec(g); // SAFE",
      '  res.send("ok");',
      "});",
      'app.post("/deep", (req, res) => {',
      "  const x = req.body.x;",
      "  d1(x);",
      "  mid(x);",
      "  run(req.body.y);",
      '  res.send("ok");',
      "});",
    ].join("\n"),
    // reached through d1 the sink is past the depth limit; the direct mid(x) call must not reuse that cut-short run
    "src/deep.ts": [
      'import { exec } from "child_process";',
      "export function run(cmd: string) {",
      "  exec(cmd); // FLAG",
      "}",
      "export function mid(c: string) { run(c); }",
      "export function d4(c: string) { mid(c); }",
      "export function d3(c: string) { d4(c); }",
      "export function d2(c: string) { d3(c); }",
      "export function d1(c: string) { d2(c); }",
    ].join("\n"),
  };

  test("callbacks get their receiver's taint, branches do not leak into each other, and a run cut short is redone", async () => {
    for (const [file, text] of Object.entries(files)) {
      mkdirSync(dirname(join(dir, file)), { recursive: true });
      writeFileSync(join(dir, file), text);
    }
    const store = openDatabase(":memory:");
    await indexAt(dir, store);
    const found = (await runChecks(loadWorkspace(dir), store)).filter((f) => f.ruleId.startsWith("taint:"));
    const got = [...new Set(found.map((f) => `${f.location.file}:${f.location.startLine}`))].sort();
    const marked = (marker: RegExp) =>
      Object.entries(files)
        .flatMap(([file, text]) => text.split("\n").flatMap((l, i) => (marker.test(l) ? [`${file}:${i + 1}`] : [])))
        .sort();
    expect(got).toEqual(marked(/\/\/ FLAG$/));
    // the helper reached from three call sites reports each source that reaches it
    const sources = found.filter((f) => f.location.file === "src/deep.ts").map((f) => (f.evidence as { source: { text: string } }).source.text);
    expect(sources.sort()).toEqual(["req.body.x", "req.body.y"]);
  });
});
