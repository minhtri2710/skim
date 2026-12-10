import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { runChecks } from "../src/rules/check.ts";
import { loadRulesConfig } from "../src/rules/config.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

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
