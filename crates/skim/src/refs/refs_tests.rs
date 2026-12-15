//! References to a symbol (test/refs.test.ts).

use std::path::PathBuf;

use super::refs::refs;
use crate::js::Value;
use crate::nav::context::NavContext;
use crate::nav::nav_tests::{at, fixture, indexed};
use crate::slice::graph::CallGraph;

/// A temporary workspace of the given files plus the app fixture's tsconfig.
fn workspace(name: &str, files: &[(&str, &str)]) -> String {
    let root: PathBuf =
        std::env::temp_dir().join(format!("skim-refs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    std::fs::copy(
        PathBuf::from(fixture("app")).join("tsconfig.json"),
        root.join("tsconfig.json"),
    )
    .unwrap();
    std::fs::canonicalize(&root)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn hits(ctx: &NavContext, target: &str, kind: &str) -> Vec<Value> {
    at(&refs(ctx, target, kind).unwrap().data, &["refs"])
        .as_array()
        .unwrap()
        .to_vec()
}

fn s(v: &Value, k: &str) -> String {
    at(v, &[k]).as_str().unwrap().to_string()
}

fn n(v: &Value, k: &str) -> i64 {
    at(v, &[k]).as_f64().unwrap() as i64
}

/// (kind, line, from) of every reference.
fn kll(ctx: &NavContext, target: &str) -> Vec<(String, i64, String)> {
    hits(ctx, target, "all")
        .iter()
        .map(|h| (s(h, "kind"), n(h, "line"), s(h, "from")))
        .collect()
}

fn expect(got: Vec<(String, i64, String)>, want: &[(&str, i64, &str)]) {
    assert_eq!(
        got,
        want.iter()
            .map(|(k, l, f)| (k.to_string(), *l, f.to_string()))
            .collect::<Vec<_>>()
    );
}

macro_rules! ctx_of {
    ($root:expr, $ctx:ident) => {
        let (ws, store) = indexed(&$root);
        let graph = CallGraph::new(&store);
        let $ctx = NavContext {
            store: &store,
            workspace: &ws,
            graph: &graph,
        };
    };
}

#[test]
fn ts_interface_type_usages_import_and_barrel_reexport() {
    let root = workspace(
        "iface",
        &[
            (
                "src/shape.ts",
                "export interface Shape {\n  area(): number;\n}\n\nexport function total(shapes: Shape[]): number {\n  return shapes.reduce((n, s) => n + s.area(), 0);\n}\n",
            ),
            (
                "src/index.ts",
                "export { Shape, total } from \"./shape\";\n",
            ),
            (
                "src/draw.ts",
                "import type { Shape } from \"./index\";\n\nexport function draw(s: Shape): string {\n  return String(s.area());\n}\n",
            ),
        ],
    );
    ctx_of!(root, ctx);
    let p = refs(&ctx, "src/shape.ts:Shape", "all").unwrap();
    let got: Vec<String> = at(&p.data, &["refs"])
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            format!(
                "{} {}:{}:{} {}",
                s(h, "kind"),
                s(h, "file"),
                n(h, "line"),
                n(h, "col"),
                s(h, "from")
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            "import src/draw.ts:1:15 src/draw.ts:<module>",
            "type src/draw.ts:3:25 src/draw.ts:draw",
            "import src/index.ts:1:10 src/index.ts:<module>",
            "type src/shape.ts:5:31 src/shape.ts:total"
        ]
    );
    let counts = at(&p.data, &["counts"]);
    assert_eq!(
        ["call", "read", "write", "type", "import"].map(|k| n(counts, k)),
        [0, 0, 0, 2, 2]
    );
    let imports: Vec<String> = hits(&ctx, "src/shape.ts:Shape", "import")
        .iter()
        .map(|h| s(h, "file"))
        .collect();
    assert_eq!(imports, ["src/draw.ts", "src/index.ts"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn java_field_constructor_writes_method_reads() {
    ctx_of!(fixture("typed"), ctx);
    let t = "java/src/main/java/com/typed/Ledger.java:Ledger.store";
    let got: Vec<(String, i64, String, String, f64)> = hits(&ctx, t, "all")
        .iter()
        .map(|h| {
            (
                s(h, "kind"),
                n(h, "line"),
                s(h, "from"),
                s(h, "source"),
                at(h, &["confidence"]).as_f64().unwrap(),
            )
        })
        .collect();
    let f = "java/src/main/java/com/typed/Ledger.java";
    assert_eq!(
        got,
        [
            (
                "write".to_string(),
                10,
                format!("{f}:Ledger.Ledger"),
                "scope".to_string(),
                0.85
            ),
            (
                "read".to_string(),
                15,
                format!("{f}:Ledger.record"),
                "scope".to_string(),
                0.85
            )
        ]
    );
    assert_eq!(hits(&ctx, t, "write").len(), 1);
}

#[test]
fn an_implementation_is_referenced_through_the_interface_member() {
    ctx_of!(fixture("typed"), ctx);
    let got: Vec<(String, i64, Option<String>, f64)> =
        hits(&ctx, "py/svc/notify.py:Email.send", "call")
            .iter()
            .map(|h| {
                (
                    s(h, "file"),
                    n(h, "line"),
                    at(h, &["via"]).as_str().map(String::from),
                    at(h, &["confidence"]).as_f64().unwrap(),
                )
            })
            .collect();
    assert_eq!(
        got,
        [(
            "py/svc/service.py".to_string(),
            20,
            Some("py/svc/notify.py:Notifier.send".to_string()),
            0.7
        )]
    );
}

#[test]
fn rust_csharp_kotlin_ruby_php_fields() {
    let root = workspace(
        "fields",
        &[
            (
                "kt/A.kt",
                "package shop\nclass A(private val repo: Repo, n: Int) : B() {\n    private var count = 0\n    val name: String = \"x\"\n    fun find(x: String): String {\n        this.count = 1\n        count += 2\n        repo.find(x)\n        val s = \"a $name ${repo.q}\"\n        return name\n    }\n}\n",
            ),
            (
                "rb/a.rb",
                "class A < B\n  attr_reader :x\n  def initialize(repo)\n    @repo = repo\n    @count = 0\n  end\n  def find(x)\n    @count += 1\n    @repo.find(\"q #{@count}\")\n    helper\n    Store.new\n  end\nend\n",
            ),
            (
                "php/A.php",
                "<?php\nnamespace App;\nuse App\\Models\\Store;\nclass A extends B {\n    private Store $store;\n    public function __construct(private Repo $repo, $n) { $this->store = new Store(); }\n    public function find(string $x): string {\n        $this->count++;\n        $this->repo->find(\"q {$this->store}\");\n        return Store::NAME . helper($x);\n    }\n}\n",
            ),
            (
                "cs/A.cs",
                "using Shop.Models;\nnamespace Shop {\n  public class A : B {\n    private readonly Store store = new Store();\n    public int Count { get; set; }\n    public string Find(string x) {\n      this.Count = 1;\n      Count++;\n      store.Put(x);\n      Store s = store;\n      return $\"q {store}\";\n    }\n  }\n}\n",
            ),
            (
                "rs/src/a.rs",
                "use crate::store::Store;\npub struct A { store: Store, count: i32 }\nimpl A {\n    fn find(&mut self, x: &str) -> Store {\n        self.count += 1;\n        let s: Store = Store::new();\n        self.store.put(x);\n        helper(self.count);\n        s\n    }\n}\n",
            ),
        ],
    );
    ctx_of!(root, ctx);
    expect(
        kll(&ctx, "kt/A.kt:A.count"),
        &[
            ("write", 6, "kt/A.kt:A.find"),
            ("write", 7, "kt/A.kt:A.find"),
        ],
    );
    expect(
        kll(&ctx, "kt/A.kt:A.name"),
        &[
            ("read", 9, "kt/A.kt:A.find"),
            ("read", 10, "kt/A.kt:A.find"),
        ],
    );
    expect(
        kll(&ctx, "rb/a.rb:A.count"),
        &[
            ("write", 5, "rb/a.rb:A.initialize"),
            ("write", 8, "rb/a.rb:A.find"),
            ("read", 9, "rb/a.rb:A.find"),
        ],
    );
    expect(
        kll(&ctx, "php/A.php:A.store"),
        &[
            ("write", 6, "php/A.php:A.__construct"),
            ("read", 9, "php/A.php:A.find"),
        ],
    );
    expect(
        kll(&ctx, "php/A.php:A.repo"),
        &[("read", 9, "php/A.php:A.find")],
    );
    expect(
        kll(&ctx, "cs/A.cs:A.Count"),
        &[
            ("write", 7, "cs/A.cs:A.Find"),
            ("write", 8, "cs/A.cs:A.Find"),
        ],
    );
    expect(
        kll(&ctx, "cs/A.cs:A.store"),
        &[
            ("read", 9, "cs/A.cs:A.Find"),
            ("read", 10, "cs/A.cs:A.Find"),
            ("read", 11, "cs/A.cs:A.Find"),
        ],
    );
    expect(
        kll(&ctx, "rs/src/a.rs:A.count"),
        &[
            ("write", 5, "rs/src/a.rs:A.find"),
            ("read", 8, "rs/src/a.rs:A.find"),
        ],
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rust_kotlin_php_imports_and_type_names_resolve_to_the_project_class() {
    ctx_of!(fixture("poly"), ctx);
    let kfl = |t: &str| -> Vec<(String, String, i64)> {
        hits(&ctx, t, "all")
            .iter()
            .map(|h| (s(h, "kind"), s(h, "file"), n(h, "line")))
            .collect()
    };
    let want = |v: &[(&str, &str, i64)]| -> Vec<(String, String, i64)> {
        v.iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), *c))
            .collect()
    };
    assert_eq!(
        kfl("rs/src/store.rs:Store"),
        want(&[
            ("import", "rs/src/main.rs", 2),
            ("read", "rs/src/main.rs", 6),
            ("type", "rs/src/store.rs", 4),
            ("read", "rs/src/store.rs", 5)
        ])
    );
    let app = "kt/src/main/kotlin/com/shop/App.kt";
    assert_eq!(
        kfl("kt/src/main/kotlin/com/shop/store/OrderStore.kt:OrderStore"),
        want(&[("import", app, 3), ("type", app, 5), ("call", app, 17)])
    );
    assert_eq!(
        kfl("php/src/Models/Store.php:Store"),
        want(&[
            ("import", "php/src/App.php", 4),
            ("call", "php/src/App.php", 8)
        ])
    );
}

#[test]
fn swift_scala_dart_c_cpp_fields() {
    let root = workspace(
        "fields2",
        &[
            (
                "swift/A.swift",
                "class A: B {\n    var count = 0\n    let repo: Repo\n    init(repo: Repo) {\n        self.repo = repo\n    }\n    func find(x: String) -> String {\n        self.count = 1\n        count += 2\n        repo.find(x)\n        return \"q \\(count)\"\n    }\n}\n",
            ),
            (
                "scala/A.scala",
                "package shop\nclass A(val repo: Repo, n: Int) extends B {\n  var count = 0\n  def find(x: String): String = {\n    this.count = 1\n    count += 2\n    repo.find(x)\n    s\"q $count\"\n  }\n}\n",
            ),
            (
                "dart/a.dart",
                "class A extends B {\n  final Repo repo;\n  int count = 0;\n  A(this.repo);\n  String find(String x) {\n    this.count = 1;\n    count += 2;\n    repo.find(x);\n    return 'q $count';\n  }\n}\n",
            ),
            (
                "cpp/a.cpp",
                "class A : public B {\npublic:\n    int count = 0;\n    Repo *repo;\n    void find(const char *x) {\n        this->count = 1;\n        count += 2;\n        repo->find(x);\n        helper(count);\n    }\n};\n",
            ),
            (
                "c/a.c",
                "struct A { int count; };\nvoid find(struct A *a) {\n    a->count = 1;\n    helper(a->count);\n}\n",
            ),
        ],
    );
    ctx_of!(root, ctx);
    expect(
        kll(&ctx, "swift/A.swift:A.count"),
        &[
            ("write", 8, "swift/A.swift:A.find"),
            ("write", 9, "swift/A.swift:A.find"),
            ("read", 11, "swift/A.swift:A.find"),
        ],
    );
    expect(
        kll(&ctx, "swift/A.swift:A.repo"),
        &[
            ("write", 5, "swift/A.swift:A.init"),
            ("read", 10, "swift/A.swift:A.find"),
        ],
    );
    expect(
        kll(&ctx, "scala/A.scala:A.count"),
        &[
            ("write", 5, "scala/A.scala:A.find"),
            ("write", 6, "scala/A.scala:A.find"),
            ("read", 8, "scala/A.scala:A.find"),
        ],
    );
    expect(
        kll(&ctx, "scala/A.scala:A.repo"),
        &[("read", 7, "scala/A.scala:A.find")],
    );
    expect(
        kll(&ctx, "dart/a.dart:A.count"),
        &[
            ("write", 6, "dart/a.dart:A.find"),
            ("write", 7, "dart/a.dart:A.find"),
            ("read", 9, "dart/a.dart:A.find"),
        ],
    );
    expect(
        kll(&ctx, "cpp/a.cpp:A.count"),
        &[
            ("write", 6, "cpp/a.cpp:A.find"),
            ("write", 7, "cpp/a.cpp:A.find"),
            ("read", 9, "cpp/a.cpp:A.find"),
        ],
    );
    expect(
        kll(&ctx, "cpp/a.cpp:A.repo"),
        &[("read", 8, "cpp/a.cpp:A.find")],
    );
    expect(
        kll(&ctx, "c/a.c:A.count"),
        &[("write", 3, "c/a.c:find"), ("read", 4, "c/a.c:find")],
    );
    let _ = std::fs::remove_dir_all(&root);
}
