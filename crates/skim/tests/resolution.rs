//! Cross-file name resolution of Go, Python, Java and Rust, each with the case that must stay unresolved.

mod support;

use std::path::{Path, PathBuf};

use support::skim;

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("skim-res-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let root = std::fs::canonicalize(&root).unwrap();
    let run = skim(&root, &["index"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    root
}

fn callees(root: &Path, target: &str) -> String {
    let run = skim(root, &["query", "callees", target]);
    assert_eq!(run.code, 0, "{target}: {}", run.stderr);
    run.stdout
}

#[test]
fn go_import_is_named_by_the_package_clause() {
    let files = |pkg: &str| {
        vec![
            ("go.mod", "module example.com/app\ngo 1.21\n".to_string()),
            (
                "main.go",
                "package main\n\nimport \"example.com/app/util/v2\"\n\nfunc main() { helper.Run() }\n".to_string(),
            ),
            ("util/v2/u.go", format!("package {pkg}\n\nfunc Run() {{}}\n")),
        ]
    };
    let run = |name: &str, pkg: &str| {
        let f = files(pkg);
        let refs: Vec<(&str, &str)> = f.iter().map(|(a, b)| (*a, b.as_str())).collect();
        callees(&project(name, &refs), "main.go:main")
    };
    assert!(run("go-yes", "helper").contains("util/v2/u.go:Run"));
    // the name used at the call site is not the files' package: nothing may be guessed
    assert!(!run("go-no", "other").contains("util/v2/u.go:Run"));
}

const PKG_INIT: &str = "from .impl import work\n";
const PKG_IMPL: &str = "def work(): pass\n";

#[test]
fn python_imports_follow_aliases_and_package_reexports() {
    let main = "from pkg import work\nfrom pkg.impl import work as w\nimport pkg.impl\n\nclass K:\n    def m(self): pass\n\ndef make() -> K: return K()\n\ndef run():\n    work()\n    w()\n    pkg.impl.work()\n    make().m()\n";
    let root = project(
        "py-yes",
        &[
            ("pkg/__init__.py", PKG_INIT),
            ("pkg/impl.py", PKG_IMPL),
            ("main.py", main),
        ],
    );
    let out = callees(&root, "main.py:run");
    assert!(out.contains("pkg/impl.py:work"), "{out}");
    assert!(out.contains("main.py:K.m"), "{out}");
    // a module that is not in the project is external, never one of the project's functions
    let external = project(
        "py-no",
        &[
            ("pkg/impl.py", PKG_IMPL),
            (
                "main.py",
                "from vendor import work\n\ndef run():\n    work()\n",
            ),
        ],
    );
    assert!(!callees(&external, "main.py:run").contains("pkg/impl.py"));
}

#[test]
fn rust_module_paths_resolve_and_ambiguous_globs_do_not() {
    let lib = "pub mod b; pub mod c; pub mod m; pub mod n;\n";
    let base: Vec<(&str, &str)> = vec![
        ("Cargo.toml", "[package]\nname = \"x\"\n"),
        ("src/lib.rs", lib),
        ("src/b.rs", "pub fn dup() {}\npub fn only_b() {}\n"),
        ("src/c.rs", "pub fn dup() {}\n"),
        ("src/n/mod.rs", "pub mod deep;\n"),
        ("src/n/deep.rs", "pub fn leaf() {}\n"),
    ];
    let with = |m: &'static str| {
        let mut f = base.clone();
        f.push(("src/m.rs", m));
        f
    };
    let m = "use crate::b::*;\nuse crate::c::*;\nuse crate::n::deep::leaf;\nuse crate::b::only_b as ob;\nmod inline { pub fn f() {} }\npub fn user() { dup(); ob(); leaf(); inline::f(); }\n";
    let out = callees(&project("rs-yes", &with(m)), "src/m.rs:user");
    assert!(
        out.contains("src/b.rs:only_b") && out.contains("src/n/deep.rs:leaf"),
        "{out}"
    );
    // dup() is exported by both glob imports: neither is chosen
    assert!(!out.contains(":dup"), "{out}");
    let unique = "use crate::c::*;\npub fn user() { dup(); }\n";
    let out = callees(&project("rs-uniq", &with(unique)), "src/m.rs:user");
    assert!(
        out.contains("src/c.rs:dup") && !out.contains("src/b.rs:dup"),
        "{out}"
    );
}

#[test]
fn rust_trait_calls_reach_every_implementation_and_only_those() {
    let lib = "pub trait Speak { fn speak(&self); }\npub struct D; pub struct C; pub struct Other;\nimpl Speak for D { fn speak(&self) {} }\nimpl Speak for C { fn speak(&self) {} }\nimpl Other { fn speak(&self) {} }\npub fn go(s: &dyn Speak) { s.speak(); }\n";
    let root = project(
        "rs-trait",
        &[
            ("Cargo.toml", "[package]\nname = \"x\"\n"),
            ("src/lib.rs", lib),
        ],
    );
    let out = callees(&root, "src/lib.rs:go");
    assert!(
        out.contains("D.speak") && out.contains("C.speak") && out.contains("Speak.speak"),
        "{out}"
    );
    assert!(!out.contains("Other.speak"), "{out}");
}

const REPO: &str = "package p;\npublic interface Repo { void save(); }\n";
const IMPL: &str = "package p;\nimport org.springframework.stereotype.Repository;\n@Repository\npublic class A implements Repo { public void save() {} }\n";
const UNRELATED: &str = "package p;\npublic class Unrelated { public void save() {} }\n";

#[test]
fn java_injected_fields_dispatch_to_implementations_only() {
    let svc = "package p;\nimport org.springframework.beans.factory.annotation.Autowired;\npublic class Svc {\n  @Autowired private Repo repo;\n  public void go() { repo.save(); }\n}\n";
    let root = project(
        "java",
        &[
            ("src/p/Repo.java", REPO),
            ("src/p/A.java", IMPL),
            ("src/p/Unrelated.java", UNRELATED),
            ("src/p/Svc.java", svc),
        ],
    );
    let out = callees(&root, "src/p/Svc.java:Svc.go");
    assert!(out.contains("A.save") && out.contains("Repo.save"), "{out}");
    assert!(!out.contains("Unrelated.save"), "{out}");
    // an untyped receiver is not guessed from the method name when several classes declare it
    let untyped = "package p;\npublic class Svc2 {\n  public void go(Object o) { o.save(); }\n}\n";
    let root = project(
        "java-untyped",
        &[
            ("src/p/A.java", IMPL),
            ("src/p/Unrelated.java", UNRELATED),
            ("src/p/Svc2.java", untyped),
        ],
    );
    let out = callees(&root, "src/p/Svc2.java:Svc2.go");
    assert!(!out.contains(".save"), "{out}");
}
