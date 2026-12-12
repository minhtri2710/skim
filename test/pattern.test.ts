import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { stringify } from "yaml";
import type { FindingFact } from "../src/model.ts";
import { compilePatternRule, patternFindings, satisfies, type Need } from "../src/rules/pattern.ts";
import { builtinPatternRule } from "../src/rules/config.ts";
import { loadGrammars } from "../src/lang/treesitter.ts";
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
  return (await patternFindings(ws, store, new SourceView(ws, await loadStatementGrammars()), ws.config)).findings;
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

describe("patterns in Kotlin, Swift, Scala, Dart and Elixir", () => {
  const rules = (language: string, str: string) => ({
    builtinPatterns: false,
    patterns: [
      { id: "q", severity: "error", message: "m", language, pattern: "$DB.query($Q, $$$REST)" },
      { id: "eq", severity: "error", message: "m", language, pattern: "$A == $A" },
      { id: "str", severity: "error", message: "m", language, pattern: `$R.send(${str})` },
    ],
  });
  const body = (decl: string, end: string, semi: string, assign: string, s: (n: string) => string) =>
    [
      decl,
      `  db.query(q, 1, 2)${semi}`,
      `  db.query(q)${semi}`,
      `  db.queryAll(q)${semi}`,
      `  ${assign}a = x == x${semi}`,
      `  ${assign}b = x == y${semi}`,
      `  r.send(${s("name")})${semi}`,
      `  r.send(${s("other")})${semi}`,
      `  r.send("plain")${semi}`,
      end,
      "",
    ].join("\n");
  const cases: [string, string, string, (n: string) => string][] = [
    ["kotlin", "App.kt", body("fun f(db: Db, r: R, q: String, x: Int, y: Int) {", "}", "", "val ", (n) => `"$${n}"`), (n) => `"$${n}"`],
    ["swift", "App.swift", body("func f(db: Db, r: R, q: String, x: Int, y: Int) {", "}", "", "let ", (n) => `"\\(${n})"`), (n) => `"\\(${n})"`],
    ["scala", "App.scala", body("object App {\n  def f(db: Db, r: R, q: String, x: Int, y: Int) = {", "}\n}", "", "val ", (n) => `s"$${n}"`), (n) => `s"$${n}"`],
    ["dart", "app.dart", body("void f(Db db, R r, String q, int x, int y) {", "}", ";", "var ", (n) => `"$${n}"`), (n) => `"$${n}"`],
    ["elixir", "app.ex", body("defmodule App do\n  def f(db, r, q, x, y) do", "end\nend", "", "", (n) => `"#{${n}}"`), (n) => `"#{${n}}"`],
  ];
  for (const [language, file, code, str] of cases) {
    test(`${language}: $X, $$$X and a repeated metavariable match; an interpolated "$name" is code, never a metavariable`, async () => {
      const shift = language === "scala" || language === "elixir" ? 1 : 0;
      const at = (n: number) => `${file}:${n + shift}`;
      expect(lines(await run({ [file]: code }, rules(language, str("name"))))).toEqual(
        [`pattern:eq ${at(5)}`, `pattern:q ${at(2)}`, `pattern:q ${at(3)}`, `pattern:str ${at(7)}`].sort(),
      );
    });
  }
});

describe("patterns in Lua", () => {
  test("$X, $$$X and a repeated metavariable match; \"$name\" in a Lua string is text, never a metavariable", async () => {
    const code = [
      "local function f(db, r, q, x, y)",
      "  db.query(q, 1, 2)",
      "  db.query(q)",
      "  db.queryAll(q)",
      "  local a = x == x",
      "  local b = x == y",
      '  r.send("$name")',
      '  r.send("other")',
      "end",
      "",
    ].join("\n");
    const rules = {
      builtinPatterns: false,
      patterns: [
        { id: "q", severity: "error", message: "m", language: "lua", pattern: "$DB.query($Q, $$$REST)" },
        { id: "eq", severity: "error", message: "m", language: "lua", pattern: "local $V = $A == $A" },
        { id: "str", severity: "error", message: "m", language: "lua", pattern: '$R.send("$S")', where: { S: { regex: "^.\\$name.$" } } },
      ],
    };
    expect(lines(await run({ "app.lua": code }, rules))).toEqual(["pattern:eq app.lua:5", "pattern:q app.lua:2", "pattern:q app.lua:3", "pattern:str app.lua:7"]);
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
        "kt/Auth.kt": "val a = Algorithm.HMAC256(\"hunter2-very-secret\")\nval b = Algorithm.HMAC256(System.getenv(\"KEY\"))\n",
        "ex/auth.ex": "defmodule Auth do\n  def a, do: Joken.Signer.create(\"HS256\", \"hunter2-very-secret\")\n  def b, do: Joken.Signer.create(\"HS256\", System.get_env(\"KEY\"))\nend\n",
      },
      ["ex/auth.ex:2", "kt/Auth.kt:1", "auth.py:2", "go/auth.go:2", "src/auth.ts:3", "src/p/Auth.java:3"],
    ],
    [
      "tls-verification-disabled",
      {
        "src/tls.ts": "import https from \"https\";\nexport const a = new https.Agent({ keepAlive: true, rejectUnauthorized: false });\nexport const b = new https.Agent({ rejectUnauthorized: true });\n",
        "tls.py": "import requests\nrequests.get('https://x', verify=False)\nrequests.get('https://x', verify=True)\n",
        "go/tls.go": "package tls\nvar a = &tls.Config{MinVersion: 1, InsecureSkipVerify: true}\nvar b = &tls.Config{InsecureSkipVerify: false}\n",
        "kt/Tls.kt": "class Tm : X509TrustManager {\n  override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {}\n  override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) { check(chain) }\n}\nval a = OkHttpClient.Builder().hostnameVerifier { _, _ -> true }\nval b = OkHttpClient.Builder().hostnameVerifier { h, _ -> h == \"x\" }\n",
        "ios/Tls.swift": "let a = ServerTrustManager(evaluators: [\"x\": DisabledTrustEvaluator()])\nlet b = ServerTrustManager(evaluators: [\"x\": PinnedCertificatesTrustEvaluator()])\n",
        "dart/tls.dart": "void f(HttpClient c) {\n  c.badCertificateCallback = (cert, host, port) => true;\n  c.badCertificateCallback = (cert, host, port) => host == 'x';\n}\n",
        "ex/tls.ex": "defmodule Tls do\n  def a(u), do: HTTPoison.get(u, [], ssl: [verify: :verify_none])\n  def b(u), do: HTTPoison.get(u, [], ssl: [verify: :verify_peer])\nend\n",
      },
      ["dart/tls.dart:2", "ex/tls.ex:2", "ios/Tls.swift:1", "kt/Tls.kt:2", "kt/Tls.kt:5", "go/tls.go:2", "src/tls.ts:2", "tls.py:2"],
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
        "kt/Tok.kt": "val resetToken = Random.nextLong()\nval jitter = Random.nextInt(100)\n",
        "sc/Tok.scala": "object Tok {\n  val sessionToken = Random.alphanumeric.take(16).mkString\n  val delay = Random.nextInt(9)\n}\n",
        "dart/tok.dart": "void f() {\n  final otp = Random().nextInt(999999);\n  final roll = Random().nextInt(6);\n  final nonce = Random.secure().nextInt(999999);\n}\n",
        "ex/tok.ex": "defmodule Tok do\n  def a do\n    token = :rand.uniform(1_000_000)\n    delay = :rand.uniform(10)\n    {token, delay}\n  end\nend\n",
      },
      ["dart/tok.dart:2", "ex/tok.ex:3", "kt/Tok.kt:1", "sc/Tok.scala:2", "src/tok.ts:1", "tok.py:2"],
    ],
    [
      "sql-string-building",
      {
        "src/sql.ts": "declare const pool: { query(q: string, v?: unknown[]): void };\ndeclare const id: string;\npool.query(`SELECT * FROM t WHERE id = ${id}`);\npool.query(\"SELECT * FROM t WHERE id = '\" + id + \"'\");\npool.query(\"SELECT * FROM t WHERE id = $1\", [id]);\npool.query(`SELECT * FROM t`);\nconst ORDER = \"ORDER BY id\";\npool.query(`SELECT * FROM t ${ORDER}`);\n",
        "sql.py": "def q(cur, x):\n    cur.execute('SELECT * FROM t WHERE id = %s' % x)\n    cur.execute(f'DELETE FROM t WHERE id = {x}')\n    cur.execute('SELECT * FROM t WHERE id = %s', (x,))\n",
        "go/sql.go": "package sql\nfunc q(db *sql.DB, id string) {\n  db.Query(fmt.Sprintf(\"SELECT * FROM t WHERE id = '%s'\", id))\n  db.Query(\"SELECT * FROM t WHERE id = $1\", id)\n}\n",
        "src/p/Repo.java": "package p;\nclass Repo {\n  void q(java.sql.Statement s, String id) throws Exception {\n    s.executeQuery(\"SELECT * FROM t WHERE id = '\" + id + \"'\");\n    s.executeQuery(\"SELECT * FROM t\");\n  }\n}\n",
        "kt/Repo.kt": "fun q(s: java.sql.Statement, id: String) {\n  s.executeQuery(\"SELECT * FROM t WHERE id = '$id'\")\n  s.executeQuery(\"SELECT * FROM t WHERE id = '\" + id + \"'\")\n  s.executeQuery(\"SELECT * FROM t WHERE id = '${ORDER}'\")\n  s.executeQuery(\"SELECT * FROM t\")\n}\n",
        "sc/Repo.scala": "object Repo {\n  def q(s: java.sql.Statement, id: String) = {\n    s.executeQuery(s\"SELECT * FROM t WHERE id = '$id'\")\n    s.executeQuery(\"SELECT * FROM t WHERE id = '\" + id + \"'\")\n    s.executeQuery(\"SELECT * FROM t WHERE id = '$id'\")\n  }\n}\n",
        "dart/repo.dart": "void q(Database db, String id) {\n  db.rawQuery(\"SELECT * FROM t WHERE id = '$id'\");\n  db.rawQuery('SELECT * FROM t WHERE id = ' + id);\n  db.rawQuery('SELECT * FROM t WHERE id = ?', [id]);\n}\n",
        "ex/repo.ex": "defmodule RepoQ do\n  def a(id), do: Repo.query(\"SELECT * FROM t WHERE id = #{id}\")\n  def b(id), do: Repo.query(\"SELECT * FROM t WHERE id = $1\", [id])\n  def c(id), do: Ecto.Adapters.SQL.query!(Repo, \"DELETE FROM t WHERE id = #{id}\", [])\nend\n",
      },
      ["dart/repo.dart:2", "dart/repo.dart:3", "ex/repo.ex:2", "ex/repo.ex:4", "kt/Repo.kt:2", "kt/Repo.kt:3", "sc/Repo.scala:3", "sc/Repo.scala:4", "go/sql.go:3", "sql.py:2", "sql.py:3", "src/p/Repo.java:4", "src/sql.ts:3", "src/sql.ts:4"],
    ],
    [
      "subprocess-shell",
      {
        "sh.py": "import subprocess\nsubprocess.run('ls ' + d, shell=True)\nsubprocess.run(['ls', d])\nsubprocess.call('ls', shell=False)\n",
        "sh.lua": "os.execute(\"ls \" .. dir)\nos.execute(\"ls\")\nlocal f = io.popen(\"cat \" .. path, \"r\")\n",
      },
      ["sh.lua:1", "sh.lua:3", "sh.py:2"],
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

describe("required words", () => {
  const show = (n: Need): string => (n === true ? "*" : n.k === "word" ? n.w : `(${n.of.map(show).join(n.k === "and" ? " & " : " | ")})`);
  const need = async (rule: object) => {
    const r = builtinPatternRule.parse({ id: "builtin/t", severity: "error", message: "m", ...rule });
    return compilePatternRule(r, await loadGrammars(r.language === "python" ? ["python"] : [])).need;
  };

  test("identifiers of a pattern are required; metavariables, literals and string metavariables are not", async () => {
    expect(show(await need({ language: "typescript", pattern: "$DB.query(`$$$`, $X)" }))).toBe("query");
    expect(show(await need({ language: "typescript", pattern: "jwt.sign($P, \"$S\")" }))).toBe("(jwt & sign)");
    expect(show(await need({ language: "python", pattern: "cursor.execute(f\"$$$Q\")" }))).toBe("(cursor & execute)");
  });

  test("any takes one branch's words, and none when a branch needs none; all joins its positives and ignores not", async () => {
    expect(show(await need({ language: "python", any: ["os.system($X)", "subprocess.call($X)"] }))).toBe("((os & system) | (call & subprocess))");
    expect(show(await need({ language: "python", any: ["os.system($X)", "$F($X)"] }))).toBe("*");
    expect(show(await need({ language: "python", all: ["$F($X)", "eval($X)", { not: "safe($X)" }] }))).toBe("eval");
    expect(show(await need({ language: "python", pattern: "$F($X)", inside: "def handler($$$):\n    $$$" }))).toBe("(def & handler)");
  });

  test("a where regex naming whole words requires one of them; other regexes require nothing", async () => {
    expect(show(await need({ language: "typescript", pattern: "$DB.$M($Q)", where: { M: { regex: "^(query|\\$queryRawUnsafe)$" } } }))).toBe("(query | $queryRawUnsafe)");
    expect(show(await need({ language: "typescript", pattern: "$DB.$M($Q)", where: { M: { regex: "^exec" } } }))).toBe("*");
    expect(show(await need({ language: "typescript", pattern: "$DB.$M($Q)", where: { M: { regex: "(?i)^(query)$" } } }))).toBe("*");
  });

  test("words are checked as substrings of the file text", () => {
    const n: Need = { k: "and", of: [{ k: "word", w: "jwt" }, { k: "or", of: [{ k: "word", w: "sign" }, { k: "word", w: "verify" }] }] };
    expect(satisfies(n, "import jwt\njwt.verify(t)")).toBe(true);
    expect(satisfies(n, "import jwt\n")).toBe(false);
    expect(satisfies(true, "")).toBe(true);
  });

  test("a file without a rule's words is not parsed: a typed rule loads no compiler project for it", async () => {
    const root = mkdtempSync(join(tmpdir(), "skim-pattern-"));
    tmps.push(root);
    mkdirSync(join(root, "src"));
    writeFileSync(join(root, "src/a.ts"), "class Log { run(q: string) {} }\nexport const log = new Log();\nlog.run('x');\n");
    writeFileSync(join(root, "src/b.ts"), "export const n = 1;\n");
    cpSync(join(import.meta.dir, "fixtures", "app", "tsconfig.json"), join(root, "tsconfig.json"));
    const typed = (word: string) => custom({ language: "typescript", pattern: `$R.${word}($S)`, where: { R: { type: "^Log$" } } });
    const loads = async (word: string) => {
      writeFileSync(join(root, ".skim-rules.yaml"), stringify(typed(word)));
      const store = openDatabase(":memory:");
      await indexAt(root, store);
      const ws = loadWorkspace(root);
      const source = new SourceView(ws, await loadStatementGrammars());
      let n = 0;
      const loaded = source.loaded.bind(source);
      source.loaded = (file) => (n++, loaded(file));
      const fs = (await patternFindings(ws, store, source, ws.config)).findings;
      return { n, found: lines(fs) };
    };
    expect(await loads("run")).toEqual({ n: 1, found: ["pattern:r src/a.ts:3"] });
    expect(await loads("absent")).toEqual({ n: 0, found: [] });
  });
});
