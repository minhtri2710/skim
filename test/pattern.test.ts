import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { stringify } from "yaml";
import type { FindingFact } from "../src/model.ts";
import { patternFindings } from "../src/rules/pattern.ts";
import { loadStatementGrammars, SourceView } from "../src/slice/source.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

/** Pattern findings over a workspace of the given files and .skim-rules.yaml (as an object). */
async function run(files: Record<string, string>, rules: object = {}): Promise<FindingFact[]> {
  const root = mkdtempSync(join(tmpdir(), "skim-pattern-"));
  tmps.push(root);
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(join(root, path, ".."), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  cpSync(join(import.meta.dir, "fixtures", "app", "tsconfig.json"), join(root, "tsconfig.json"));
  writeFileSync(join(root, ".skim-rules.yaml"), stringify(rules));
  const store = openDatabase(":memory:");
  await indexAt(root, store);
  const ws = loadWorkspace(root);
  return patternFindings(ws, store, new SourceView(ws, await loadStatementGrammars()), ws.config);
}

const lines = (fs: readonly FindingFact[]) => fs.map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine}`).sort();
const custom = (rule: object) => ({ builtinPatterns: false, patterns: [{ id: "r", severity: "error", message: "m", ...rule }] });

describe("structural patterns", () => {
  test("a template literal pattern matches interpolated and plain templates, not string literals", async () => {
    const fs = await run(
      { "src/q.ts": "declare const db: { query(q: string): void };\nconst id = 1;\ndb.query(`SELECT ${id}`);\ndb.query(`SELECT 1`);\ndb.query(\"SELECT 1\");\n" },
      custom({ language: "typescript", pattern: "$DB.query(`$$$`)", message: "query on $DB" }),
    );
    expect(lines(fs)).toEqual(["pattern:r src/q.ts:3", "pattern:r src/q.ts:4"]);
    expect(fs[0]!.message).toBe("query on db");
    expect(fs[0]!.evidence).toMatchObject({ bindings: { DB: "db" }, match: { at: "src/q.ts:3:1" }, provenance: { source: "ast", confidence: 1 } });
  });

  test("a Python % pattern matches the formatted call only; notInside excludes the guarded one", async () => {
    const py = [
      "def a(cursor, x):",
      "    cursor.execute('SELECT %s' % x)",
      "    cursor.execute('SELECT %s', (x,))",
      "",
      "def b(cursor, x):",
      "    try:",
      "        cursor.execute('SELECT %s' % x)",
      "    except Exception as e:",
      "        pass",
      "",
    ].join("\n");
    expect(lines(await run({ "app.py": py }, custom({ language: "python", pattern: "cursor.execute($Q % $X)" })))).toEqual(["pattern:r app.py:2", "pattern:r app.py:7"]);
    const guarded = custom({ language: "python", pattern: "cursor.execute($Q % $X)", notInside: "try:\n    $$$\nexcept:\n    $$$" });
    expect(lines(await run({ "app.py": py }, guarded))).toEqual(["pattern:r app.py:2"]);
  });

  test("a repeated metavariable needs equal code", async () => {
    const fs = await run({ "src/eq.ts": "declare const x: number, y: number;\nexport const a = x == x;\nexport const b = x == y;\nexport const c = x  ==  x;\n" }, custom({ language: "typescript", pattern: "$A == $A" }));
    expect(lines(fs)).toEqual(["pattern:r src/eq.ts:2", "pattern:r src/eq.ts:4"]);
  });

  test("where regex filters a binding; where type uses the checker and the scope resolver", async () => {
    const ts = "class Db { run(q: string) {} }\nclass Log { run(q: string) {} }\nconst db = new Db();\nconst log = new Log();\ndb.run('a');\nlog.run('b');\ndb.run('c');\n";
    expect(lines(await run({ "src/w.ts": ts }, custom({ language: "typescript", pattern: "$R.run($S)", where: { S: { regex: "^'[ac]'$" } } })))).toEqual([
      "pattern:r src/w.ts:5",
      "pattern:r src/w.ts:7",
    ]);
    expect(lines(await run({ "src/w.ts": ts }, custom({ language: "typescript", pattern: "$R.run($S)", where: { R: { type: "^Log$" } } })))).toEqual(["pattern:r src/w.ts:6"]);
    const java = "package p;\nclass Db { void run(String q) {} }\nclass Log { void run(String q) {} }\nclass App {\n  void go(Db db, Log log) {\n    db.run(\"a\");\n    log.run(\"b\");\n  }\n}\n";
    const fs = await run({ "src/p/App.java": java }, custom({ language: "java", pattern: "$R.run($S)", where: { R: { type: "^Db$" } } }));
    expect(lines(fs)).toEqual(["pattern:r src/p/App.java:6"]);
    expect(fs[0]!.evidence).toMatchObject({ provenance: { source: "scope" } });
  });

  test("a pattern that does not parse, or a where on an unknown metavariable, fails the run", async () => {
    await expect(run({ "a.py": "x = 1\n" }, custom({ language: "python", pattern: "def (:" }))).rejects.toThrow(/does not parse as one python/);
    await expect(run({ "a.py": "x = 1\n" }, custom({ language: "python", pattern: "f($X)", where: { Y: { regex: "a" } } }))).rejects.toThrow(/Y is not a metavariable/);
  });
});

describe("built-in pattern pack", () => {
  const cases: [string, Record<string, string>, string[]][] = [
    [
      "jwt-hardcoded-secret",
      {
        "src/auth.ts": "import jwt from \"jsonwebtoken\";\ndeclare const key: string;\nexport const a = jwt.sign({ sub: 1 }, \"hunter2-very-secret\");\nexport const b = jwt.sign({ sub: 1 }, key);\n",
        "auth.py": "import jwt, os\na = jwt.encode({'sub': 1}, 'hunter2-very-secret', algorithm='HS256')\nb = jwt.encode({'sub': 1}, os.environ['KEY'], algorithm='HS256')\n",
        "go/auth.go": "package auth\nfunc a(t *jwt.Token) { t.SignedString([]byte(\"hunter2-very-secret\")) }\nfunc b(t *jwt.Token, k []byte) { t.SignedString(k) }\n",
        "src/p/Auth.java": "package p;\nclass Auth {\n  Object a = Algorithm.HMAC256(\"hunter2-very-secret\");\n  Object b = Algorithm.HMAC256(System.getenv(\"KEY\"));\n}\n",
      },
      ["auth.py:2", "go/auth.go:2", "src/auth.ts:3", "src/p/Auth.java:3"],
    ],
    [
      "tls-verification-disabled",
      {
        "src/tls.ts": "import https from \"https\";\nexport const a = new https.Agent({ keepAlive: true, rejectUnauthorized: false });\nexport const b = new https.Agent({ rejectUnauthorized: true });\n",
        "tls.py": "import requests\nrequests.get('https://x', verify=False)\nrequests.get('https://x', verify=True)\n",
        "go/tls.go": "package tls\nvar a = &tls.Config{MinVersion: 1, InsecureSkipVerify: true}\nvar b = &tls.Config{InsecureSkipVerify: false}\n",
      },
      ["go/tls.go:2", "src/tls.ts:2", "tls.py:2"],
    ],
    [
      "weak-password-hash",
      {
        "src/hash.ts": "import crypto from \"crypto\";\ndeclare const password: string, body: string;\nexport const a = crypto.createHash(\"md5\").update(password).digest(\"hex\");\nexport const b = crypto.createHash(\"md5\").update(body).digest(\"hex\");\nexport const c = crypto.createHash(\"sha256\").update(password).digest(\"hex\");\n",
        "hash.py": "import hashlib\ndef h(password, data):\n    a = hashlib.sha1(password.encode())\n    b = hashlib.md5(data)\n",
        "go/hash.go": "package hash\nfunc h(password string, data string) {\n  _ = md5.Sum([]byte(password))\n  _ = md5.Sum([]byte(data))\n}\n",
      },
      ["go/hash.go:3", "hash.py:3", "src/hash.ts:3"],
    ],
    [
      "insecure-random-token",
      {
        "src/tok.ts": "export const resetToken = Math.random().toString(36);\nexport const jitter = Math.random() * 100;\n",
        "tok.py": "import random\nsession_id = random.getrandbits(64)\ndelay = random.random()\n",
      },
      ["src/tok.ts:1", "tok.py:2"],
    ],
    [
      "sql-string-building",
      {
        "src/sql.ts": "declare const pool: { query(q: string, v?: unknown[]): void };\ndeclare const id: string;\npool.query(`SELECT * FROM t WHERE id = ${id}`);\npool.query(\"SELECT * FROM t WHERE id = '\" + id + \"'\");\npool.query(\"SELECT * FROM t WHERE id = $1\", [id]);\npool.query(`SELECT * FROM t`);\nconst ORDER = \"ORDER BY id\";\npool.query(`SELECT * FROM t ${ORDER}`);\n",
        "sql.py": "def q(cur, x):\n    cur.execute('SELECT * FROM t WHERE id = %s' % x)\n    cur.execute(f'DELETE FROM t WHERE id = {x}')\n    cur.execute('SELECT * FROM t WHERE id = %s', (x,))\n",
        "go/sql.go": "package sql\nfunc q(db *sql.DB, id string) {\n  db.Query(fmt.Sprintf(\"SELECT * FROM t WHERE id = '%s'\", id))\n  db.Query(\"SELECT * FROM t WHERE id = $1\", id)\n}\n",
        "src/p/Repo.java": "package p;\nclass Repo {\n  void q(java.sql.Statement s, String id) throws Exception {\n    s.executeQuery(\"SELECT * FROM t WHERE id = '\" + id + \"'\");\n    s.executeQuery(\"SELECT * FROM t\");\n  }\n}\n",
      },
      ["go/sql.go:3", "sql.py:2", "sql.py:3", "src/p/Repo.java:4", "src/sql.ts:3", "src/sql.ts:4"],
    ],
    [
      "subprocess-shell",
      { "sh.py": "import subprocess\nsubprocess.run('ls ' + d, shell=True)\nsubprocess.run(['ls', d])\nsubprocess.call('ls', shell=False)\n" },
      ["sh.py:2"],
    ],
  ];
  for (const [rule, files, expected] of cases) {
    test(rule, async () => {
      const fs = await run(files);
      expect(lines(fs.filter((f) => f.ruleId === `pattern:builtin/${rule}`))).toEqual(expected.map((e) => `pattern:builtin/${rule} ${e}`).sort());
      expect(fs.filter((f) => f.ruleId !== `pattern:builtin/${rule}`)).toEqual([]);
    });
  }

  test("secrets bound to redacted metavariables never appear in full", async () => {
    const fs = await run({ "auth.py": "import jwt\na = jwt.encode({'sub': 1}, 'hunter2-very-secret', algorithm='HS256')\n" });
    expect(JSON.stringify(fs)).not.toContain("hunter2-very");
    expect(fs[0]!.message).toBe("JWT key is a string literal ('hun...[21 chars]): load it from configuration or a secret store");
  });

  test("builtinPatterns: false turns the pack off", async () => {
    expect(await run({ "sh.py": "import subprocess\nsubprocess.run('ls', shell=True)\n" }, { builtinPatterns: false })).toEqual([]);
  });
});
