//! The incremental index of syntax-analyzed languages (Java, Python, Go) equals a fresh index after every kind of edit,
//! and an edit that leaves what other files can see of a file alone does not re-extract them.

use std::path::Path;

use skim::index::frontend::Native;
use skim::index::{IndexReport, index_workspace};
use skim::store::{Store, open_database};
use skim::tmpdir::TmpDir;
use skim::workspace::load_workspace;

const JAVA: &[(&str, &str)] = &[
    (
        "src/main/java/p/Repo.java",
        "package p;\n\npublic class Repo {\n    private int count = 1;\n\n    public String find(String id) {\n        return id + count;\n    }\n\n    public int size() {\n        return count;\n    }\n}\n",
    ),
    (
        "src/main/java/p/Service.java",
        "package p;\n\npublic class Service {\n    private final Repo repo = new Repo();\n\n    public String load(String id) {\n        return repo.find(id);\n    }\n}\n",
    ),
    (
        "src/main/java/q/Api.java",
        "package q;\n\nimport p.Service;\n\npublic class Api {\n    public String get(String id) {\n        return new Service().load(id);\n    }\n}\n",
    ),
    (
        "src/main/java/r/Free.java",
        "package r;\n\npublic class Free {\n    public int one() {\n        return 1;\n    }\n}\n",
    ),
];

const PYTHON: &[(&str, &str)] = &[
    (
        "app/repo.py",
        "class Repo:\n    def find(self, id: str) -> str:\n        return id\n\n\ndef make():\n    return Repo()\n",
    ),
    (
        "app/service.py",
        "from app.repo import make\n\n\ndef load(id):\n    return make().find(id)\n",
    ),
    (
        "app/api.py",
        "from app.service import load\n\n\ndef get(id):\n    return load(id)\n",
    ),
    ("app/__init__.py", ""),
    ("app/other.py", "def one():\n    return 1\n"),
];

const GO: &[(&str, &str)] = &[
    ("go.mod", "module example.test/m\n\ngo 1.21\n"),
    (
        "repo/repo.go",
        "package repo\n\ntype Repo struct{ n int }\n\nfunc (r *Repo) Find(id string) string {\n\treturn id\n}\n",
    ),
    (
        "svc/svc.go",
        "package svc\n\nimport \"example.test/m/repo\"\n\nfunc Load(id string) string {\n\tr := &repo.Repo{}\n\treturn r.Find(id)\n}\n",
    ),
    (
        "main.go",
        "package main\n\nimport \"example.test/m/svc\"\n\nfunc main() {\n\tsvc.Load(\"x\")\n}\n",
    ),
    (
        "other/other.go",
        "package other\n\nfunc One() int {\n\treturn 1\n}\n",
    ),
];

fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn replace(root: &Path, path: &str, from: &str, to: &str) {
    let text = std::fs::read_to_string(root.join(path)).unwrap();
    assert!(text.contains(from), "{from}");
    write(root, path, &text.replace(from, to));
}

fn index(root: &Path, store: &Store) -> IndexReport {
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    index_workspace(&ws, store, &Native).unwrap()
}

fn fresh_dump(root: &Path) -> String {
    let store = open_database(":memory:").unwrap();
    index(root, &store);
    store.dump().unwrap().to_json()
}

/// Indexes the project, applies the edit, indexes again; the store then equals a fresh one. Returns the second report.
fn after(label: &str, files: &[(&str, &str)], edit: impl Fn(&Path)) -> IndexReport {
    let root = TmpDir::new(label);
    for (path, text) in files {
        write(&root, path, text);
    }
    let store = open_database(":memory:").unwrap();
    let first = index(&root, &store);
    let sources = files.iter().filter(|(p, _)| !p.ends_with(".mod")).count();
    assert_eq!(first.reextracted.len(), sources, "{label}");
    edit(&root);
    let report = index(&root, &store);
    assert_eq!(
        store.dump().unwrap().to_json(),
        fresh_dump(&root),
        "{label}: the incremental store differs from a fresh index"
    );
    report
}

fn names(r: &IndexReport) -> Vec<&str> {
    r.reextracted.iter().map(String::as_str).collect()
}

#[test]
fn a_java_body_edit_stays_in_its_file_though_the_package_sees_it() {
    let r = after("incs-java-body", JAVA, |root| {
        replace(
            root,
            "src/main/java/p/Repo.java",
            "return id + count;",
            "return id + \"-\" + count;",
        );
    });
    assert_eq!(names(&r), ["src/main/java/p/Repo.java"]);
}

#[test]
fn a_java_call_edit_in_a_body_stays_in_its_file() {
    let r = after("incs-java-call", JAVA, |root| {
        replace(
            root,
            "src/main/java/p/Service.java",
            "return repo.find(id);",
            "repo.size();\n        return repo.find(id);",
        );
    });
    assert_eq!(names(&r), ["src/main/java/p/Service.java"]);
}

#[test]
fn a_java_signature_edit_re_extracts_what_sees_it_and_not_the_rest() {
    let r = after("incs-java-signature", JAVA, |root| {
        replace(
            root,
            "src/main/java/p/Repo.java",
            "public int size()",
            "public long size()",
        );
    });
    let n = names(&r);
    assert!(n.contains(&"src/main/java/p/Repo.java"), "{n:?}");
    assert!(n.contains(&"src/main/java/p/Service.java"), "{n:?}");
    assert!(!n.contains(&"src/main/java/r/Free.java"), "{n:?}");
}

/// The callees of a symbol in the store, sorted.
fn callees_of(root: &Path, id: &str) -> Vec<String> {
    let store = open_database(":memory:").unwrap();
    index(root, &store);
    let mut v: Vec<String> = store
        .edges_from(id, Some(&["calls"]))
        .unwrap()
        .into_iter()
        .map(|e| e.to_id)
        .collect();
    v.sort();
    v
}

#[test]
fn a_java_parameter_type_edit_rebinds_the_overloaded_calls_that_see_it() {
    const OVERLOADED: &[(&str, &str)] = &[
        (
            "src/main/java/p/Repo.java",
            "package p;\n\npublic class Repo {\n    public String find(String id) {\n        return id;\n    }\n\n    public String find(long id) {\n        return \"\" + id;\n    }\n}\n",
        ),
        (
            "src/main/java/p/Service.java",
            "package p;\n\npublic class Service {\n    private final Repo repo = new Repo();\n\n    public String load(int id) {\n        return repo.find(id);\n    }\n}\n",
        ),
    ];
    let (load, long) = (
        "src/main/java/p/Service.java#Service.load",
        "src/main/java/p/Repo.java#Repo.find@8",
    );
    let root = TmpDir::new("incs-java-overload-check");
    for (path, text) in OVERLOADED {
        write(&root, path, text);
    }
    assert_eq!(callees_of(&root, load), [long]);
    // the int argument now fits neither (String, boolean): no edge to either, the call is left unresolved
    let r = after("incs-java-overload", OVERLOADED, |root| {
        replace(
            root,
            "src/main/java/p/Repo.java",
            "find(long id)",
            "find(boolean id)",
        );
    });
    assert!(names(&r).contains(&"src/main/java/p/Service.java"));
    let edited = TmpDir::new("incs-java-overload-after");
    for (path, text) in OVERLOADED {
        write(
            &edited,
            path,
            &text.replace("find(long id)", "find(boolean id)"),
        );
    }
    assert_eq!(callees_of(&edited, load), ["unresolved:find"]);
}

#[test]
fn a_java_new_method_is_seen_by_the_files_that_could_call_it() {
    let r = after("incs-java-add", JAVA, |root| {
        replace(
            root,
            "src/main/java/p/Repo.java",
            "    public int size()",
            "    public int extra() {\n        return 2;\n    }\n\n    public int size()",
        );
    });
    assert!(names(&r).contains(&"src/main/java/p/Service.java"));
}

#[test]
fn a_java_rename_and_a_delete_match_a_fresh_index() {
    after("incs-java-rename", JAVA, |root| {
        std::fs::rename(
            root.join("src/main/java/r/Free.java"),
            root.join("src/main/java/r/Another.java"),
        )
        .unwrap();
        replace(
            root,
            "src/main/java/r/Another.java",
            "class Free",
            "class Another",
        );
    });
    after("incs-java-delete", JAVA, |root| {
        std::fs::remove_file(root.join("src/main/java/p/Repo.java")).unwrap();
    });
}

#[test]
fn a_python_body_edit_stays_in_its_file() {
    let r = after("incs-py-body", PYTHON, |root| {
        replace(
            root,
            "app/repo.py",
            "        return id\n",
            "        return id.strip()\n",
        );
    });
    assert_eq!(names(&r), ["app/repo.py"]);
}

#[test]
fn a_python_return_expression_edit_without_a_declared_type_reaches_importers() {
    let r = after("incs-py-returns", PYTHON, |root| {
        replace(root, "app/repo.py", "return Repo()", "return Other()");
    });
    assert!(names(&r).contains(&"app/service.py"), "{:?}", names(&r));
}

#[test]
fn a_line_shifting_body_edit_in_go_or_python_stays_conservative_and_exact() {
    // later definitions move, and structural overrides carry a definition's line into other files' facts
    let r = after("incs-py-shift", PYTHON, |root| {
        replace(
            root,
            "app/repo.py",
            "        return id\n",
            "        print(id)\n        return id\n",
        );
    });
    assert!(names(&r).contains(&"app/repo.py"));
    let r = after("incs-go-shift", GO, |root| {
        replace(
            root,
            "repo/repo.go",
            "\treturn id\n",
            "\t_ = id\n\treturn id\n",
        );
    });
    assert!(names(&r).contains(&"repo/repo.go"));
}

#[test]
fn a_python_new_definition_re_extracts_its_importers_only() {
    let r = after("incs-py-add", PYTHON, |root| {
        replace(
            root,
            "app/repo.py",
            "def make():",
            "def extra():\n    return 2\n\n\ndef make():",
        );
    });
    let n = names(&r);
    assert!(
        n.contains(&"app/repo.py") && n.contains(&"app/service.py"),
        "{n:?}"
    );
    assert!(!n.contains(&"app/other.py"), "{n:?}");
}

#[test]
fn a_python_rename_and_a_delete_match_a_fresh_index() {
    after("incs-py-rename", PYTHON, |root| {
        std::fs::rename(root.join("app/repo.py"), root.join("app/store.py")).unwrap();
        replace(root, "app/service.py", "app.repo", "app.store");
    });
    after("incs-py-delete", PYTHON, |root| {
        std::fs::remove_file(root.join("app/other.py")).unwrap();
    });
}

#[test]
fn a_go_body_edit_stays_in_its_file() {
    let r = after("incs-go-body", GO, |root| {
        replace(
            root,
            "repo/repo.go",
            "\treturn id\n",
            "\treturn id + \"!\"\n",
        );
    });
    assert_eq!(names(&r), ["repo/repo.go"]);
}

#[test]
fn a_go_signature_edit_reaches_its_importers_and_not_the_rest() {
    let r = after("incs-go-signature", GO, |root| {
        replace(
            root,
            "repo/repo.go",
            "Find(id string) string",
            "Find(id string, n int) string",
        );
    });
    let n = names(&r);
    assert!(
        n.contains(&"repo/repo.go") && n.contains(&"svc/svc.go"),
        "{n:?}"
    );
    assert!(!n.contains(&"other/other.go"), "{n:?}");
}

#[test]
fn a_go_rename_and_a_delete_match_a_fresh_index() {
    after("incs-go-rename", GO, |root| {
        std::fs::rename(root.join("repo/repo.go"), root.join("repo/store.go")).unwrap();
    });
    after("incs-go-delete", GO, |root| {
        std::fs::remove_file(root.join("other/other.go")).unwrap();
    });
}

/// A v2 package whose clause differs from its directory, imported unaliased by two files and aliased by a third, with an
/// external test package beside it; svc also imports a second package with its own clause.
const GO_CLAUSE: &[(&str, &str)] = &[
    ("go.mod", "module example.test/m\n\ngo 1.21\n"),
    (
        "util/v2/a.go",
        "package helper\n\nfunc Run() int {\n\treturn 1\n}\n",
    ),
    (
        "util/v2/b.go",
        "package helper\n\nfunc Stop() int {\n\treturn 2\n}\n",
    ),
    (
        "util/v2/a_test.go",
        "package helper_test\n\nfunc TestRun() {}\n",
    ),
    (
        "store/v3/kv.go",
        "package kv\n\nfunc Get() int {\n\treturn 3\n}\n",
    ),
    (
        "main.go",
        "package main\n\nimport \"example.test/m/util/v2\"\n\nfunc main() {\n\thelper.Run()\n}\n",
    ),
    (
        "svc/svc.go",
        "package svc\n\nimport (\n\t\"example.test/m/util/v2\"\n\t\"example.test/m/store/v3\"\n)\n\nfunc Load() int {\n\treturn helper.Stop() + kv.Get()\n}\n",
    ),
    (
        "cmd/cli.go",
        "package cmd\n\nimport h2 \"example.test/m/util/v2\"\n\nfunc Cli() int {\n\treturn h2.Run()\n}\n",
    ),
];

fn calls_of(root: &Path, id: &str) -> Vec<String> {
    let store = open_database(":memory:").unwrap();
    index(root, &store);
    let mut v: Vec<String> = store
        .edges_from(id, Some(&["calls"]))
        .unwrap()
        .into_iter()
        .map(|e| e.to_id)
        .collect();
    v.sort();
    v
}

#[test]
fn go_package_clauses_name_unaliased_imports_after_every_edit() {
    let root = TmpDir::new("incs-go-clause-fresh");
    for (path, text) in GO_CLAUSE {
        write(&root, path, text);
    }
    assert_eq!(calls_of(&root, "main.go#main"), ["util/v2/a.go#Run"]);
    assert_eq!(
        calls_of(&root, "svc/svc.go#Load"),
        ["store/v3/kv.go#Get", "util/v2/b.go#Stop"]
    );
    assert_eq!(calls_of(&root, "cmd/cli.go#Cli"), ["util/v2/a.go#Run"]);
    // one file of the package disagrees: the name resolves nothing for both unaliased importers, the alias still does
    let r = after("incs-go-clause-split", GO_CLAUSE, |root| {
        replace(root, "util/v2/b.go", "package helper", "package other");
    });
    assert!(names(&r).contains(&"util/v2/b.go"), "{:?}", names(&r));
    // the files agree again under a new name: neither importer's helper resolves
    after("incs-go-clause-rename", GO_CLAUSE, |root| {
        replace(root, "util/v2/a.go", "package helper", "package util");
        replace(root, "util/v2/b.go", "package helper", "package util");
    });
    // a disagreeing file added to, then the only other file removed from the package
    after("incs-go-clause-add", GO_CLAUSE, |root| {
        write(
            root,
            "util/v2/c.go",
            "package other

func Other() {}
",
        );
    });
    after("incs-go-clause-remove", GO_CLAUSE, |root| {
        std::fs::remove_file(root.join("util/v2/b.go")).unwrap();
    });
    // an external test package beside it changes nothing
    let r = after("incs-go-clause-test", GO_CLAUSE, |root| {
        replace(
            root,
            "util/v2/a_test.go",
            "package helper_test",
            "package nope_test",
        );
    });
    assert_eq!(names(&r), ["util/v2/a_test.go"]);
}

#[test]
fn go_package_clause_edits_rebind_the_unaliased_calls() {
    let edited = |label: &str, edit: &dyn Fn(&Path)| {
        let root = TmpDir::new(label);
        for (path, text) in GO_CLAUSE {
            write(&root, path, text);
        }
        edit(&root);
        (
            calls_of(&root, "main.go#main"),
            calls_of(&root, "svc/svc.go#Load"),
            calls_of(&root, "cmd/cli.go#Cli"),
        )
    };
    let none: Vec<String> = Vec::new();
    let split = edited("incs-go-clause-split-fresh", &|root| {
        replace(root, "util/v2/b.go", "package helper", "package other");
    });
    assert_eq!(
        split,
        (
            none.clone(),
            vec!["store/v3/kv.go#Get".to_string()],
            vec!["util/v2/a.go#Run".to_string()]
        )
    );
    let removed = edited("incs-go-clause-remove-fresh", &|root| {
        replace(root, "util/v2/b.go", "package helper", "package other");
        std::fs::remove_file(root.join("util/v2/b.go")).unwrap();
    });
    assert_eq!(removed.0, ["util/v2/a.go#Run"]);
}

#[test]
fn an_unchanged_syntax_tree_re_extracts_nothing() {
    let r = after("incs-none", JAVA, |_| {});
    assert!(r.reextracted.is_empty());
}

const GO_ROUTES: &str = "package main\n\nimport \"net/http\"\n\nfunc main() {\n\thttp.HandleFunc(\"/a\", onA)\n\thttp.HandleFunc(\"/b\", onB)\n}\n";
const GO_HANDLERS: &str = "package main\n\nimport \"net/http\"\n\nfunc onA(w http.ResponseWriter, r *http.Request) {\n\tw.WriteHeader(200)\n}\n\nfunc onB(w http.ResponseWriter, r *http.Request) {\n\tw.WriteHeader(200)\n}\n";

/// Applies the edit to a project whose routes file registers the handlers of another, in both file orders; the store
/// then equals a fresh one. The edit gets the paths of the routes and the handlers file.
fn after_routes(label: &str, edit: impl Fn(&Path, &str, &str)) -> Vec<Vec<String>> {
    [("a.go", "z.go"), ("z.go", "a.go")]
        .into_iter()
        .map(|(routes, handlers)| {
            let files = [GO[0], (routes, GO_ROUTES), (handlers, GO_HANDLERS)];
            let label = format!("{label}-{}", &routes[..1]);
            after(&label, &files, |root| edit(root, routes, handlers)).reextracted
        })
        .collect()
}

#[test]
fn a_handler_body_edit_keeps_the_entry_points_another_file_registers() {
    let extracted = after_routes("handler-body", |root, _, handlers| {
        replace(
            root,
            handlers,
            "onA(w http.ResponseWriter, r *http.Request) {\n\tw.WriteHeader(200)",
            "onA(w http.ResponseWriter, r *http.Request) {\n\tw.WriteHeader(204)",
        );
    });
    assert_eq!(extracted, [["z.go"], ["a.go"]]);
}

#[test]
fn a_handler_rename_or_delete_matches_a_fresh_index() {
    after_routes("handler-rename", |root, _, handlers| {
        replace(root, handlers, "onA", "onC");
    });
    after_routes("handler-delete", |root, _, handlers| {
        std::fs::remove_file(root.join(handlers)).unwrap();
    });
}

#[test]
fn a_handler_moved_to_a_third_file_matches_a_fresh_index() {
    after_routes("handler-move", |root, _, handlers| {
        let (head, on_b) = GO_HANDLERS.split_once("func onB").unwrap();
        write(root, handlers, head);
        let moved = format!("package main\n\nimport \"net/http\"\n\nfunc onB{on_b}");
        write(root, "m.go", &moved);
    });
}

#[test]
fn a_handler_two_files_register_keeps_the_same_registration_after_any_edit() {
    let again = GO_ROUTES.replace("main()", "again()");
    let files = [
        GO[0],
        ("a.go", GO_ROUTES),
        ("b.go", &again),
        ("z.go", GO_HANDLERS),
    ];
    for (file, from, to) in [
        ("z.go", "200", "204"),
        ("a.go", "func main() {", "func main() {\n\tprintln()"),
        ("b.go", "func again() {", "func again() {\n\tprintln()"),
    ] {
        after("handler-twice", &files, |root| {
            replace(root, file, from, to)
        });
    }
}

#[test]
fn an_entry_point_two_files_register_stays_until_both_drop_it() {
    let again = GO_ROUTES.replace("main()", "again()");
    for (one, two, handlers) in [("a.go", "b.go", "z.go"), ("y.go", "z.go", "a.go")] {
        for (dropping, by_delete, left) in [
            (&[one][..], false, 2),
            (&[two], false, 2),
            (&[one], true, 2),
            (&[two], true, 2),
            (&[one, two], false, 1),
        ] {
            let root = TmpDir::new("handler-drop");
            for (path, text) in [
                GO[0],
                (one, GO_ROUTES),
                (two, &again),
                (handlers, GO_HANDLERS),
            ] {
                write(&root, path, text);
            }
            let store = open_database(":memory:").unwrap();
            assert_eq!(index(&root, &store).entry_points, 2, "each is counted once");
            for file in dropping {
                if by_delete {
                    std::fs::remove_file(root.join(file)).unwrap();
                } else {
                    replace(&root, file, "\thttp.HandleFunc(\"/a\", onA)\n", "");
                }
                index(&root, &store);
                assert_eq!(
                    store.dump().unwrap().to_json(),
                    fresh_dump(&root),
                    "{file} of {dropping:?} dropped, deleted: {by_delete}"
                );
            }
            let listed = store.list_entry_points().unwrap();
            assert_eq!(listed.len(), left, "{dropping:?} dropped: {listed:?}");
            assert_eq!(index(&root, &store).entry_points, left as i64);
        }
    }
}

#[test]
fn an_edit_of_the_routes_and_the_handlers_matches_a_fresh_index() {
    after_routes("handler-both", |root, routes, handlers| {
        replace(root, routes, "\"/a\"", "\"/c\"");
        replace(root, handlers, "200", "204");
    });
}

#[test]
fn a_go_body_edit_keeps_the_overrides_an_interface_of_another_file_records() {
    let mut files = GO.to_vec();
    files[2].1 = "package svc\n\nimport \"example.test/m/repo\"\n\ntype Finder interface {\n\tFind(id string) string\n}\n\nfunc Load(id string) string {\n\tr := &repo.Repo{}\n\treturn r.Find(id)\n}\n";
    let r = after("go-overrides-body", &files, |root| {
        replace(root, "repo/repo.go", "return id", "return id + id");
    });
    assert_eq!(names(&r), ["repo/repo.go"]);
}

#[test]
fn a_routes_file_put_back_matches_a_fresh_index() {
    for (routes, handlers) in [("a.go", "z.go"), ("z.go", "a.go")] {
        after("routes-back", &[GO[0], (handlers, GO_HANDLERS)], |root| {
            write(root, routes, GO_ROUTES);
        });
    }
}

#[test]
fn extracting_every_file_again_keeps_or_heals_the_entry_points() {
    for (routes, handlers) in [("a.go", "z.go"), ("z.go", "a.go")] {
        let root = TmpDir::new("extract-again");
        for (path, text) in [GO[0], (routes, GO_ROUTES), (handlers, GO_HANDLERS)] {
            write(&root, path, text);
        }
        let store = open_database(":memory:").unwrap();
        index(&root, &store);
        for lost in ["", "DELETE FROM entry_points"] {
            // as after a raised extractor version: no stored facts key is current
            store.run("UPDATE file_stats SET facts_key = ''").unwrap();
            if !lost.is_empty() {
                store.run(lost).unwrap();
            }
            assert_eq!(index(&root, &store).reextracted.len(), 2);
            assert_eq!(
                store.list_entry_points().unwrap().len(),
                2,
                "{routes} {lost}"
            );
        }
    }
}
