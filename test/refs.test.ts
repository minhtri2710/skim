import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { Session } from "../src/ops.ts";
import { refs, type RefHit } from "../src/refs/refs.ts";
import { openDatabase } from "../src/store/db.ts";

const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

function workspace(files: Record<string, string>): string {
  const root = mkdtempSync(join(tmpdir(), "skim-refs-"));
  tmps.push(root);
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(join(root, path, ".."), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  cpSync(join(import.meta.dir, "fixtures", "app", "tsconfig.json"), join(root, "tsconfig.json"));
  return root;
}

async function session(root: string): Promise<Session> {
  const s = new Session(root, openDatabase(":memory:"));
  await s.refresh();
  return s;
}

const at = (h: RefHit) => `${h.kind} ${h.file}:${h.line}:${h.col} ${h.from}`;

describe("skim refs", () => {
  test("a TS interface: type usages in other files, its import, and the re-export of a barrel", async () => {
    const root = workspace({
      "src/shape.ts": "export interface Shape {\n  area(): number;\n}\n\nexport function total(shapes: Shape[]): number {\n  return shapes.reduce((n, s) => n + s.area(), 0);\n}\n",
      "src/index.ts": 'export { Shape, total } from "./shape";\n',
      "src/draw.ts": 'import type { Shape } from "./index";\n\nexport function draw(s: Shape): string {\n  return String(s.area());\n}\n',
    });
    const s = await session(root);
    const p = await refs(s, "src/shape.ts:Shape", "all");
    expect(p.data.refs.map(at)).toEqual([
      "import src/draw.ts:1:15 src/draw.ts:<module>",
      "type src/draw.ts:3:25 src/draw.ts:draw",
      "import src/index.ts:1:10 src/index.ts:<module>",
      "type src/shape.ts:5:31 src/shape.ts:total",
    ]);
    expect(p.data.counts).toEqual({ call: 0, read: 0, write: 0, type: 2, import: 2 });
    expect((await refs(s, "src/shape.ts:Shape", "import")).data.refs.map((h) => h.file)).toEqual(["src/draw.ts", "src/index.ts"]);
  });

  test("a Java field: the constructor writes it, a method reads it", async () => {
    const s = await session(join(import.meta.dir, "fixtures", "typed"));
    const p = await refs(s, "java/src/main/java/com/typed/Ledger.java:Ledger.store", "all");
    expect(p.data.refs.map((h) => [h.kind, h.line, h.from, h.source, h.confidence])).toEqual([
      ["write", 10, "java/src/main/java/com/typed/Ledger.java:Ledger.Ledger", "scope", 0.85],
      ["read", 15, "java/src/main/java/com/typed/Ledger.java:Ledger.record", "scope", 0.85],
    ]);
    expect((await refs(s, "java/src/main/java/com/typed/Ledger.java:Ledger.store", "write")).data.refs).toHaveLength(1);
  });

  test("an implementation is referenced by calls through the interface member it implements", async () => {
    const s = await session(join(import.meta.dir, "fixtures", "typed"));
    const p = await refs(s, "py/svc/notify.py:Email.send", "call");
    expect(p.data.refs.map((h) => [h.file, h.line, h.via, h.confidence])).toEqual([["py/svc/service.py", 20, "py/svc/notify.py:Notifier.send", 0.7]]);
  });

  test("rust, c#, kotlin, ruby and php fields: writes and reads through self, this, @ivars and implicit this", async () => {
    const root = workspace({
      "kt/A.kt": "package shop\nclass A(private val repo: Repo, n: Int) : B() {\n    private var count = 0\n    val name: String = \"x\"\n    fun find(x: String): String {\n        this.count = 1\n        count += 2\n        repo.find(x)\n        val s = \"a $name ${repo.q}\"\n        return name\n    }\n}\n",
      "rb/a.rb": "class A < B\n  attr_reader :x\n  def initialize(repo)\n    @repo = repo\n    @count = 0\n  end\n  def find(x)\n    @count += 1\n    @repo.find(\"q #{@count}\")\n    helper\n    Store.new\n  end\nend\n",
      "php/A.php": "<?php\nnamespace App;\nuse App\\Models\\Store;\nclass A extends B {\n    private Store $store;\n    public function __construct(private Repo $repo, $n) { $this->store = new Store(); }\n    public function find(string $x): string {\n        $this->count++;\n        $this->repo->find(\"q {$this->store}\");\n        return Store::NAME . helper($x);\n    }\n}\n",
      "cs/A.cs": "using Shop.Models;\nnamespace Shop {\n  public class A : B {\n    private readonly Store store = new Store();\n    public int Count { get; set; }\n    public string Find(string x) {\n      this.Count = 1;\n      Count++;\n      store.Put(x);\n      Store s = store;\n      return $\"q {store}\";\n    }\n  }\n}\n",
      "rs/src/a.rs": "use crate::store::Store;\npub struct A { store: Store, count: i32 }\nimpl A {\n    fn find(&mut self, x: &str) -> Store {\n        self.count += 1;\n        let s: Store = Store::new();\n        self.store.put(x);\n        helper(self.count);\n        s\n    }\n}\n",
    });
    const s = await session(root);
    const hits = async (target: string) => (await refs(s, target, "all")).data.refs.map((h) => [h.kind, h.line, h.from]);
    expect(await hits("kt/A.kt:A.count")).toEqual([
      ["write", 6, "kt/A.kt:A.find"],
      ["write", 7, "kt/A.kt:A.find"],
    ]);
    expect(await hits("kt/A.kt:A.name")).toEqual([
      ["read", 9, "kt/A.kt:A.find"],
      ["read", 10, "kt/A.kt:A.find"],
    ]);
    expect(await hits("rb/a.rb:A.count")).toEqual([
      ["write", 5, "rb/a.rb:A.initialize"],
      ["write", 8, "rb/a.rb:A.find"],
      ["read", 9, "rb/a.rb:A.find"],
    ]);
    expect(await hits("php/A.php:A.store")).toEqual([
      ["write", 6, "php/A.php:A.__construct"],
      ["read", 9, "php/A.php:A.find"],
    ]);
    expect(await hits("php/A.php:A.repo")).toEqual([["read", 9, "php/A.php:A.find"]]);
    expect(await hits("cs/A.cs:A.Count")).toEqual([
      ["write", 7, "cs/A.cs:A.Find"],
      ["write", 8, "cs/A.cs:A.Find"],
    ]);
    expect(await hits("cs/A.cs:A.store")).toEqual([
      ["read", 9, "cs/A.cs:A.Find"],
      ["read", 10, "cs/A.cs:A.Find"],
      ["read", 11, "cs/A.cs:A.Find"],
    ]);
    expect(await hits("rs/src/a.rs:A.count")).toEqual([
      ["write", 5, "rs/src/a.rs:A.find"],
      ["read", 8, "rs/src/a.rs:A.find"],
    ]);
  });

  test("rust, kotlin and php imports and type names resolve to the project class", async () => {
    const s = await session(join(import.meta.dir, "fixtures", "poly"));
    const hits = async (target: string) => (await refs(s, target, "all")).data.refs.map((h) => [h.kind, h.file, h.line]);
    expect(await hits("rs/src/store.rs:Store")).toEqual([
      ["import", "rs/src/main.rs", 2],
      ["read", "rs/src/main.rs", 6],
      ["type", "rs/src/store.rs", 4],
      ["read", "rs/src/store.rs", 5],
    ]);
    expect(await hits("kt/src/main/kotlin/com/shop/store/OrderStore.kt:OrderStore")).toEqual([
      ["import", "kt/src/main/kotlin/com/shop/App.kt", 3],
      ["type", "kt/src/main/kotlin/com/shop/App.kt", 5],
      ["call", "kt/src/main/kotlin/com/shop/App.kt", 17],
    ]);
    expect(await hits("php/src/Models/Store.php:Store")).toEqual([
      ["import", "php/src/App.php", 4],
      ["call", "php/src/App.php", 8],
    ]);
  });

  test("swift, scala, dart, c and c++ fields: writes and reads through self, this, implicit this and struct pointers", async () => {
    const root = workspace({
      "swift/A.swift": 'class A: B {\n    var count = 0\n    let repo: Repo\n    init(repo: Repo) {\n        self.repo = repo\n    }\n    func find(x: String) -> String {\n        self.count = 1\n        count += 2\n        repo.find(x)\n        return "q \\(count)"\n    }\n}\n',
      "scala/A.scala": 'package shop\nclass A(val repo: Repo, n: Int) extends B {\n  var count = 0\n  def find(x: String): String = {\n    this.count = 1\n    count += 2\n    repo.find(x)\n    s"q $count"\n  }\n}\n',
      "dart/a.dart": "class A extends B {\n  final Repo repo;\n  int count = 0;\n  A(this.repo);\n  String find(String x) {\n    this.count = 1;\n    count += 2;\n    repo.find(x);\n    return 'q $count';\n  }\n}\n",
      "cpp/a.cpp": "class A : public B {\npublic:\n    int count = 0;\n    Repo *repo;\n    void find(const char *x) {\n        this->count = 1;\n        count += 2;\n        repo->find(x);\n        helper(count);\n    }\n};\n",
      "c/a.c": "struct A { int count; };\nvoid find(struct A *a) {\n    a->count = 1;\n    helper(a->count);\n}\n",
    });
    const s = await session(root);
    const hits = async (target: string) => (await refs(s, target, "all")).data.refs.map((h) => [h.kind, h.line, h.from]);
    expect(await hits("swift/A.swift:A.count")).toEqual([
      ["write", 8, "swift/A.swift:A.find"],
      ["write", 9, "swift/A.swift:A.find"],
      ["read", 11, "swift/A.swift:A.find"],
    ]);
    expect(await hits("swift/A.swift:A.repo")).toEqual([
      ["write", 5, "swift/A.swift:A.init"],
      ["read", 10, "swift/A.swift:A.find"],
    ]);
    expect(await hits("scala/A.scala:A.count")).toEqual([
      ["write", 5, "scala/A.scala:A.find"],
      ["write", 6, "scala/A.scala:A.find"],
      ["read", 8, "scala/A.scala:A.find"],
    ]);
    expect(await hits("scala/A.scala:A.repo")).toEqual([["read", 7, "scala/A.scala:A.find"]]);
    expect(await hits("dart/a.dart:A.count")).toEqual([
      ["write", 6, "dart/a.dart:A.find"],
      ["write", 7, "dart/a.dart:A.find"],
      ["read", 9, "dart/a.dart:A.find"],
    ]);
    expect(await hits("cpp/a.cpp:A.count")).toEqual([
      ["write", 6, "cpp/a.cpp:A.find"],
      ["write", 7, "cpp/a.cpp:A.find"],
      ["read", 9, "cpp/a.cpp:A.find"],
    ]);
    expect(await hits("cpp/a.cpp:A.repo")).toEqual([["read", 8, "cpp/a.cpp:A.find"]]);
    expect(await hits("c/a.c:A.count")).toEqual([
      ["write", 3, "c/a.c:find"],
      ["read", 4, "c/a.c:find"],
    ]);
  });
});
