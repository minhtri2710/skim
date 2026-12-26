//! Which names a changed file still gives to its users: re-exports after a move, the kind of an export, names that now
//! stand for another symbol, __all__, CommonJS, and entry points that are left only in tests.

mod support;

use std::path::Path;

use serde_json::Value;
use skim::tmpdir::TmpDir;
use support::{skim, write_file};

fn git(root: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
}

type Files<'a> = &'a [(&'a str, &'a str)];

/// A repository with base committed and head staged; a file with the text "-" is deleted.
fn repo(label: &str, base: Files, head: Files) -> TmpDir {
    let root = TmpDir::canonical(&format!("names-{label}"));
    write_file(&root, ".gitignore", ".skim/\n");
    write_file(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"allowJs\":true,\"target\":\"es2022\",\"module\":\"esnext\",\"moduleResolution\":\"bundler\"}}\n",
    );
    write_file(
        &root,
        "package.json",
        "{\"name\":\"lib\",\"version\":\"1.0.0\",\"dependencies\":{\"express\":\"4\"}}\n",
    );
    write_file(
        &root,
        "Cargo.toml",
        "[package]\nname = \"r\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    for (f, t) in base {
        write_file(&root, f, t);
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "feat: base"]);
    for (f, t) in head {
        if *t == "-" {
            std::fs::remove_file(root.join(f)).unwrap();
        } else {
            write_file(&root, f, t);
        }
    }
    git(&root, &["add", "-A"]);
    root
}

/// The exit code and data.lost of blast, and all of its data.
fn blast(label: &str, base: Files, head: Files) -> (i32, Value, Value) {
    let root = repo(label, base, head);
    let r = skim(&root, &["blast", "--base", "HEAD", "--json"]);
    assert!(
        (0..3).contains(&r.code),
        "{label}: {}{}",
        r.stdout,
        r.stderr
    );
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    (r.code, v["data"]["lost"].clone(), v["data"].clone())
}

/// Exit code, the group of data.lost that must hold a row, and what the row must hold; "none": no row in any group.
struct Want<'a>(i32, &'a str, &'a [&'a str]);

const GROUPS: &[&str] = &[
    "exportedSymbols",
    "reexports",
    "changedReexports",
    "entryPoints",
    "effects",
    "unknown",
];

/// Label, files of the base, files the head changes, and what is wanted.
type Case<'a> = (
    &'a str,
    Vec<(&'a str, &'a str)>,
    Vec<(&'a str, &'a str)>,
    Want<'a>,
);

/// Runs every case and lists all that fail.
fn run(name: &str, cases: &[Case]) {
    let mut bad = Vec::new();
    for (label, base, head, Want(code, group, words)) in cases {
        let (got, lost, _) = blast(&format!("{name}-{label}"), base, head);
        let mut why = Vec::new();
        if got != *code {
            why.push(format!("exit {got}, not {code}"));
        }
        if *group == "none" {
            for g in GROUPS {
                if lost[*g].as_array().is_some_and(|a| !a.is_empty()) {
                    why.push(format!("{g} is not empty"));
                }
            }
        } else {
            let rows = lost[*group].as_array().cloned().unwrap_or_default();
            let hit = rows
                .iter()
                .filter(|r| words.iter().all(|w| r.to_string().contains(w)))
                .count();
            if hit != 1 {
                why.push(format!("{hit} rows of {group} hold {words:?}"));
            }
        }
        if !why.is_empty() {
            bad.push(format!("CASE {label}: {} in {lost}", why.join("; ")));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {}\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
}

const K: &str = "export const k = 1;\n";
const RUN: &str = "function run(a: number): number {\n  const q = a * 9;\n  return q + 4;\n}\n";
const PY: &str = "def run(a):\n    q = a * 9\n    return q + 4\n";
const RS: &str = "pub fn run(a: i32) -> i32 {\n    let q = a * 9;\n    q + 4\n}\n";

fn named() -> String {
    format!("export {RUN}")
}

fn default() -> String {
    format!("export default {RUN}")
}

fn user(import: &str) -> String {
    format!("{import}\nexport function use(): number {{\n  return run(1);\n}}\n")
}

#[test]
fn an_old_place_keeps_a_symbol_only_when_that_is_proven() {
    let (named, default) = (named(), default());
    let by_default = user("import run from \"./a\";");
    let by_name = user("import { run } from \"./a\";");
    let other = "export function run(a: string): string {\n  return a;\n}\n";
    // label, text that moves, its user, what the old file says after, a third file, exit code, whether it keeps it
    type Case<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        i32,
        Option<bool>,
    );
    let ts: &[Case] = &[
        (
            "default-star",
            &default,
            &by_default,
            "export * from \"./b\";\n",
            K,
            2,
            Some(false),
        ),
        (
            "default-as-name",
            &default,
            &by_default,
            "export { run } from \"./b\";\n",
            K,
            2,
            Some(false),
        ),
        (
            "default-kept",
            &default,
            &by_default,
            "export { default } from \"./b\";\n",
            K,
            0,
            Some(true),
        ),
        (
            "default-again",
            &default,
            &by_default,
            "import run from \"./b\";\nexport default run;\n",
            K,
            2,
            None,
        ),
        (
            "star",
            &named,
            &by_name,
            "export * from \"./b\";\n",
            K,
            0,
            Some(true),
        ),
        (
            "star-hidden",
            &named,
            &by_name,
            "export * from \"./b\";\nconst x = 1;\nexport { x as run };\n",
            K,
            2,
            Some(false),
        ),
        (
            "two-stars",
            &named,
            &by_name,
            "export * from \"./b\";\nexport * from \"./c\";\n",
            other,
            2,
            None,
        ),
        (
            "two-stars-apart",
            &named,
            &by_name,
            "export * from \"./b\";\nexport * from \"./c\";\n",
            "export const c = 1;\n",
            0,
            Some(true),
        ),
        (
            "star-of-star",
            &named,
            &by_name,
            "export * from \"./c\";\n",
            "export * from \"./b\";\n",
            0,
            Some(true),
        ),
        (
            "import-type",
            &named,
            &by_name,
            "import type { run } from \"./b\";\nexport { run };\n",
            K,
            2,
            Some(false),
        ),
        (
            "comment",
            &named,
            &by_name,
            "/*\nexport { run } from \"./b\";\n*/\nexport const z = \"http://x\";\n",
            K,
            2,
            Some(false),
        ),
    ];
    let mut bad = Vec::new();
    let mut check = |label: &str, base: Files, head: Files, code: i32, keeps: Option<bool>| {
        let (got, lost, _) = blast(&format!("kept-{label}"), base, head);
        let said = &lost["moved"]["symbols"][0]["oldPathKeepsIt"];
        if got != code
            || *said != keeps.map_or(Value::Null, Value::Bool)
            || !lost["moved"]["symbols"][0].is_object()
        {
            bad.push(format!(
                "CASE {label}: exit {got}, keeps {said}, not {code} {keeps:?}: {lost}"
            ));
        }
    };
    for (label, text, user, left, third, code, keeps) in ts {
        check(
            label,
            &[
                ("src/a.ts", text),
                ("src/b.ts", "export const b = 1;\n"),
                ("src/c.ts", third),
                ("src/u.ts", user),
            ],
            &[
                ("src/a.ts", left),
                ("src/b.ts", &format!("export const b = 1;\n{text}")),
            ],
            *code,
            *keeps,
        );
    }
    let from = "from pkg.b import run\n";
    let py = [
        ("py", from.to_string(), 0, Some(true)),
        (
            "py-typing",
            "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    from pkg.b import run\n"
                .into(),
            2,
            None,
        ),
        (
            "py-if",
            "import sys\nif sys.platform == \"x\":\n    from pkg.b import run\n".into(),
            2,
            None,
        ),
        (
            "py-one-line",
            "import sys\nif sys.platform == \"x\": from pkg.b import run\n".into(),
            2,
            None,
        ),
        (
            "py-try",
            "try:\n    from pkg.b import run\nexcept ImportError:\n    pass\n".into(),
            2,
            None,
        ),
        (
            "py-function",
            "def f():\n    from pkg.b import run\n    return run\n".into(),
            2,
            Some(false),
        ),
        ("py-assigned", format!("{from}run = None\n"), 2, None),
        ("py-deleted", format!("{from}del run\n"), 2, None),
        (
            "py-star-after",
            format!("{from}from pkg.c import *\n"),
            0,
            Some(true),
        ),
        (
            "py-star-over",
            format!("{from}from pkg.d import *\n"),
            2,
            None,
        ),
        (
            "py-string",
            format!("\"\"\"\n{from}\"\"\"\nK = 1\n"),
            2,
            Some(false),
        ),
        (
            "py-lazy",
            "def __getattr__(name):\n    import pkg.b\n    return getattr(pkg.b, name)\n".into(),
            2,
            None,
        ),
    ];
    for (label, left, code, keeps) in &py {
        check(
            label,
            &[
                ("pkg/__init__.py", ""),
                ("pkg/a.py", PY),
                ("pkg/b.py", "B = 1\n"),
                ("pkg/c.py", "C = 1\n"),
                (
                    "pkg/d.py",
                    "import sys\nif sys.platform == \"x\":\n    run = None\n",
                ),
                (
                    "pkg/u.py",
                    "from pkg.a import run\n\n\ndef use():\n    return run(1)\n",
                ),
            ],
            &[
                ("pkg/a.py", left),
                ("pkg/b.py", &format!("B = 1\n\n\n{PY}")),
            ],
            *code,
            *keeps,
        );
    }
    let rs = [
        ("rs", "pub use crate::b::run;\n", 0, Some(true)),
        ("rs-glob", "pub use crate::b::*;\n", 0, Some(true)),
        (
            "rs-glob-hidden",
            "pub use crate::b::*;\nuse crate::c::other as run;\n",
            1,
            None,
        ),
        ("rs-cfg", "#[cfg(unix)]\npub use crate::b::run;\n", 1, None),
        (
            "rs-cfg-line",
            "#[cfg(unix)] pub use crate::b::run;\n",
            1,
            None,
        ),
        (
            "rs-allow",
            "#[allow(unused_imports)]\npub use crate::b::run;\n",
            0,
            Some(true),
        ),
        (
            "rs-inner",
            "pub mod t {\n    pub use crate::b::run;\n}\n",
            1,
            None,
        ),
    ];
    for (label, left, code, keeps) in rs {
        check(
            label,
            &[
                ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
                ("src/a.rs", RS),
                ("src/b.rs", "pub const B: i32 = 1;\n"),
                ("src/c.rs", "pub fn other() -> i32 {\n    1\n}\n"),
            ],
            &[
                ("src/a.rs", left),
                ("src/b.rs", &format!("pub const B: i32 = 1;\n{RS}")),
            ],
            code,
            keeps,
        );
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn an_entry_point_left_only_in_a_test_is_lost() {
    let route = "import express from \"express\";\nconst app = express();\nfunction list(req: any, res: any) { res.send(\"x\"); }\napp.get(\"/list\", list);\n";
    for (label, before, after) in [("stays", route, route), ("comes", K, route)] {
        let (code, lost, data) = blast(
            &format!("entry-{label}"),
            &[("src/x.ts", route), ("test/app.test.ts", before)],
            &[("src/x.ts", K), ("test/app.test.ts", after)],
        );
        assert_eq!(code, 2, "{label}: {lost}");
        assert!(
            lost["entryPoints"].to_string().contains("GET /list"),
            "{label}: {lost}"
        );
        assert_eq!(lost["still"], serde_json::json!([]), "{label}");
        assert_eq!(
            lost["moved"]["entryPoints"],
            serde_json::json!([]),
            "{label}"
        );
        let rows = data["entryPoints"].to_string();
        assert!(
            rows.contains("removed") && rows.contains("src/x.ts"),
            "{label}: {rows}"
        );
    }
    // one that was only in a test keeps its level
    let (code, lost, data) = blast(
        "entry-test",
        &[("test/app.test.ts", route)],
        &[("test/app.test.ts", K)],
    );
    assert_eq!(code, 2, "{}", data["entryPoints"]);
    assert_eq!(lost["entryPoints"], serde_json::json!([]), "{lost}");
}

#[test]
fn a_reexport_that_stands_for_another_symbol_is_changed() {
    let named = named();
    let other = "export function run(a: string, b: string): string {\n  return a + b;\n}\n";
    let (a, b) = (
        "export { run } from \"./a\";\n",
        "export { run } from \"./b\";\n",
    );
    let rs_other = "pub fn run(a: &str) -> usize {\n    a.len()\n}\n";
    let lib = |m: &str| format!("mod a;\nmod b;\npub use {m}::run;\n");
    let cfg = lib("a").replace("pub use", "#[cfg(unix)]\npub use");
    let base = |i: &'static str, b: &'static str| {
        vec![
            ("src/a.ts", named.as_str()),
            ("src/b.ts", b),
            ("src/index.ts", i),
        ]
    };
    let rust = |l: &'static str| vec![("src/a.rs", RS), ("src/b.rs", rs_other), ("src/lib.rs", l)];
    let (lib_a, lib_b): (&'static str, &'static str) = (lib("a").leak(), lib("b").leak());
    run(
        "changed",
        &[
            (
                "other",
                base(a, other),
                vec![("src/index.ts", b)],
                Want(
                    1,
                    "changedReexports",
                    &["src/a.ts:run", "src/b.ts:run", "src/index.ts:1"],
                ),
            ),
            (
                "own",
                base(a, K),
                vec![("src/index.ts", other)],
                Want(1, "changedReexports", &["src/a.ts:run", "src/index.ts:run"]),
            ),
            (
                "package",
                base("export { run } from \"one\";\n", K),
                vec![("src/index.ts", "export { run } from \"two\";\n")],
                Want(1, "changedReexports", &["one", "two"]),
            ),
            (
                "moved-only",
                base(a, K),
                vec![
                    ("src/a.ts", K),
                    ("src/b.ts", named.as_str()),
                    ("src/index.ts", b),
                ],
                // its user at base is the file that passed it on
                Want(2, "none", &[]),
            ),
            (
                "alias-to-star",
                base("export { run as go } from \"./a\";\n", K),
                vec![("src/index.ts", "export * from \"./a\";\n")],
                Want(1, "reexports", &["go"]),
            ),
            (
                "name-to-star",
                base(a, K),
                vec![("src/index.ts", "export * from \"./a\";\n")],
                Want(0, "none", &[]),
            ),
            (
                "rust",
                rust(lib_a),
                vec![("src/lib.rs", lib_b)],
                Want(1, "changedReexports", &["src/a.rs:run", "src/b.rs:run"]),
            ),
            (
                "rust-cfg",
                rust(lib_a),
                vec![("src/lib.rs", cfg.as_str())],
                Want(1, "unknown", &["src/lib.rs:run"]),
            ),
        ],
    );
}

#[test]
fn a_default_export_is_not_a_named_one() {
    let (named, default) = (named(), default());
    let after = |s: &str| format!("{RUN}{s}\n");
    let (st_default, st_named) = (after("export default run;"), after("export { run };"));
    let (st_x, st_y) = (after("export { run as x };"), after("export { run as y };"));
    let both = after("export default run;\nexport { run };");
    let by_default = user("import run from \"./a\";");
    let by_name = user("import { run } from \"./a\";");
    let a = |t: &'static str, u: &'static str| vec![("src/a.ts", t), ("src/u.ts", u)];
    let s = |t: &str| -> &'static str { t.to_string().leak() };
    run(
        "kind",
        &[
            (
                "to-named",
                a(s(&default), s(&by_default)),
                vec![("src/a.ts", s(&named))],
                Want(2, "exportedSymbols", &["src/a.ts:run", "default"]),
            ),
            (
                "to-default",
                a(s(&named), s(&by_name)),
                vec![("src/a.ts", s(&default))],
                Want(
                    2,
                    "exportedSymbols",
                    &["src/a.ts:run", "no longer exported as run"],
                ),
            ),
            (
                "unused",
                a(s(&default), K),
                vec![("src/a.ts", s(&named))],
                Want(1, "exportedSymbols", &["src/a.ts:run", "default"]),
            ),
            (
                "statement",
                a(s(&st_default), K),
                vec![("src/a.ts", s(&st_named))],
                Want(1, "exportedSymbols", &["src/a.ts:run", "default"]),
            ),
            (
                "alias",
                a(s(&st_x), K),
                vec![("src/a.ts", s(&st_y))],
                Want(
                    1,
                    "exportedSymbols",
                    &["src/a.ts:run", "no longer exported as x"],
                ),
            ),
            (
                "added",
                a(s(&st_default), s(&by_default)),
                vec![("src/a.ts", s(&both))],
                Want(0, "none", &[]),
            ),
            (
                "form",
                a(s(&st_default), s(&by_default)),
                vec![("src/a.ts", s(&default))],
                Want(0, "none", &[]),
            ),
            (
                "body",
                a(s(&default), s(&by_default)),
                vec![("src/a.ts", s(&default.replace("+ 4", "+ 5")))],
                Want(0, "none", &[]),
            ),
        ],
    );
}

#[test]
fn a_name_that_leaves_commonjs_exports_is_lost() {
    let f = "function gone(a) {\n  return a;\n}\nfunction keep(a) {\n  return a + 1;\n}\n";
    let js = |t: &str| -> &'static str { format!("{f}{t}\n").leak() };
    let case = |b: &str, h: &str| (vec![("src/index.js", js(b))], vec![("src/index.js", js(h))]);
    let lost: &[&str] = &["src/index.js:gone", "src/index.js:7"];
    let mut cases = Vec::new();
    for (label, b, h, want) in [
        (
            "literal",
            "module.exports = { gone, keep };",
            "module.exports = { keep };",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "keys",
            "module.exports = { gone: gone, 'keep': keep, m() { return [1, 2]; } };",
            "module.exports = { \"keep\": keep, m() { return [1, 2]; } };",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "member",
            "exports.gone = (a) => a;\nmodule.exports.keep = keep;",
            "module.exports.keep = keep;",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "replaced",
            "exports.gone = 1;",
            "exports.gone = 1;\nmodule.exports = { keep };",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "layout",
            "module.exports = { gone, keep };",
            "// names\nmodule.exports = {\n  \"keep\": keep,\n  gone, // first\n};",
            Want(0, "none", &[]),
        ),
        (
            "form",
            "module.exports = { gone, keep };",
            "exports.gone = gone;\nexports.keep = keep;",
            Want(0, "none", &[]),
        ),
        (
            "added",
            "module.exports = { keep };",
            "module.exports = { gone, keep };",
            Want(0, "none", &[]),
        ),
        (
            "spread",
            "module.exports = { gone, ...keep };",
            "module.exports = { ...keep };",
            Want(1, "unknown", &["src/index.js"]),
        ),
        (
            "computed",
            "module.exports = { gone };",
            "module.exports = make({ gone });",
            Want(1, "unknown", &["src/index.js"]),
        ),
        (
            "conditional",
            "exports.gone = gone;",
            "if (keep(1)) {\n  exports.gone = gone;\n}",
            Want(1, "unknown", &["src/index.js"]),
        ),
        (
            "other-same",
            "module.exports = make(gone);",
            "module.exports = make(gone);\nkeep(1);",
            Want(0, "none", &[]),
        ),
        (
            "function-body",
            "module.exports = function main() { return 1; };",
            "module.exports = function main() { return 2; };",
            Want(0, "none", &[]),
        ),
        (
            "to-esm",
            "module.exports = { gone, keep };",
            "export { gone, keep };",
            Want(1, "unknown", &["src/index.js"]),
        ),
    ] {
        let (b, h) = case(b, h);
        cases.push((label, b, h, want));
    }
    run("cjs", &cases);
    // the function goes too: told once
    let (code, lost, _) = blast(
        "cjs-once",
        &[(
            "src/index.js",
            js("exports.gone = gone;\nexports.keep = keep;"),
        )],
        &[(
            "src/index.js",
            "function keep(a) {\n  return a + 1;\n}\nexports.keep = keep;\n",
        )],
    );
    assert_eq!(code, 1, "{lost}");
    assert_eq!(
        lost["exportedSymbols"].as_array().unwrap().len(),
        1,
        "{lost}"
    );
}

#[test]
fn a_name_that_leaves_all_is_lost() {
    let f = "def gone(a):\n    return a\n\n\ndef keep(a):\n    return a + 1\n\n\n";
    let py = |t: &str| -> &'static str { format!("{f}{t}\n").leak() };
    let lost: &[&str] = &[
        "pkg/a.py:gone",
        "pkg/a.py:9",
        "no longer in __all__",
        "still defined",
    ];
    let unknown: &[&str] = &["pkg/a.py", "__all__"];
    let both = "__all__ = [\"gone\", \"keep\"]";
    let mut cases = Vec::new();
    for (label, b, h, want) in [
        (
            "list",
            both,
            "__all__ = [\"keep\"]",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "tuple",
            "__all__ = (\"gone\", \"keep\")",
            "__all__ = (\"keep\",)",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "plus",
            "__all__ = [\"gone\"]\n__all__ += [\"keep\"]",
            "__all__ = []\n__all__ += (\"keep\",)",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "extend",
            "__all__ = [\"gone\"]\n__all__.extend([\"keep\"])",
            "__all__ = [\"keep\"]",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "typed",
            "__all__: list[str] = [\"gone\", \"keep\"]",
            "__all__: list[str] = [\"keep\"]",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "layout",
            both,
            "# names\n__all__ = [\n    'keep',  # \"x\"\n    'gone',\n]",
            Want(0, "none", &[]),
        ),
        (
            "form",
            both,
            "__all__ = [\"gone\"]\n__all__ += [\"keep\"]",
            Want(0, "none", &[]),
        ),
        ("grown", "__all__ = [\"keep\"]", both, Want(0, "none", &[])),
        (
            "computed",
            both,
            "__all__ = [n for n in dir() if n != \"gone\"]",
            Want(1, "unknown", unknown),
        ),
        (
            "conditional",
            both,
            "__all__ = [\"keep\"]\nif gone(1):\n    __all__ += [\"gone\"]",
            Want(1, "unknown", unknown),
        ),
        (
            "computed-same",
            "__all__ = names()",
            "__all__ = names()\nX = 1",
            Want(0, "none", &[]),
        ),
        (
            "added-hides",
            "X = 1",
            "X = 1\n__all__ = [\"keep\"]",
            Want(1, "unknown", unknown),
        ),
        (
            "added-value",
            "X = 1",
            "X = 1\n__all__ = [\"gone\", \"keep\"]",
            Want(1, "unknown", &["__all__", "X"]),
        ),
        (
            "added-all",
            "_x = 1",
            "_x = 1\n__all__ = [\"gone\", \"keep\"]",
            Want(0, "none", &[]),
        ),
        ("dropped", both, "X = 1", Want(1, "unknown", unknown)),
        (
            "docstring",
            both,
            "\"\"\"\n__all__ = []\n\"\"\"\n__all__ = [\"keep\", \"gone\"]",
            Want(0, "none", &[]),
        ),
    ] {
        cases.push((
            label,
            vec![("pkg/a.py", py(b))],
            vec![("pkg/a.py", py(h))],
            want,
        ));
    }
    // a value the index has no symbol of, gone from the file as well
    cases.push((
        "value",
        vec![(
            "pkg/a.py",
            "LIMIT = 1\nK = 2\n__all__ = [\"LIMIT\", \"K\"]\n",
        )],
        vec![("pkg/a.py", "K = 2\n__all__ = [\"K\"]\n")],
        Want(
            1,
            "exportedSymbols",
            &["pkg/a.py:LIMIT", "no longer defined"],
        ),
    ));
    run("all", &cases);
    // the function goes too, or the import that gave the name: told once
    for (label, file, base, head) in [
        (
            "once",
            "pkg/a.py",
            py(both),
            "def keep(a):\n    return a + 1\n\n\n__all__ = [\"keep\"]\n",
        ),
        (
            "import",
            "pkg/__init__.py",
            "from .a import gone, keep\n__all__ = [\"gone\", \"keep\"]\n",
            "from .a import keep\n__all__ = [\"keep\"]\n",
        ),
    ] {
        let mut files = vec![("pkg/a.py", f)];
        files.retain(|x| x.0 != file);
        files.push((file, base));
        let (code, lost, _) = blast(&format!("all-{label}"), &files, &[(file, head)]);
        assert_eq!(code, 1, "{label}: {lost}");
        assert_eq!(
            lost["exportedSymbols"].as_array().unwrap().len(),
            1,
            "{label}: {lost}"
        );
        assert_eq!(lost["unknown"], serde_json::json!([]), "{label}");
    }
}

#[test]
fn a_file_that_became_the_index_of_a_directory_is_not_said_to_be_gone() {
    let named = named();
    let by_name = user("import { run } from \"./m\";");
    for (label, base, from, to, text) in [
        (
            "ts",
            vec![("src/u.ts", by_name.as_str())],
            "src/m.ts",
            "src/m/index.ts",
            named.as_str(),
        ),
        (
            "rs",
            vec![(
                "src/lib.rs",
                "pub mod m;\npub fn u() -> i32 {\n    m::run(1)\n}\n",
            )],
            "src/m.rs",
            "src/m/mod.rs",
            RS,
        ),
        (
            "py",
            vec![(
                "u.py",
                "from m import run\n\n\ndef use():\n    return run(1)\n",
            )],
            "m.py",
            "m/__init__.py",
            PY,
        ),
    ] {
        let mut files = base.clone();
        files.push((from, text));
        let (code, lost, data) = blast(
            &format!("index-{label}"),
            &files,
            &[(from, "-"), (to, text)],
        );
        assert_eq!(code, 2, "{label}: {lost}");
        let how = lost["moved"]["symbols"][0]["how"].to_string();
        assert!(
            how.contains("import path still works is not known"),
            "{label}: {how}"
        );
        assert_eq!(
            lost["moved"]["symbols"][0]["oldPathKeepsIt"],
            Value::Null,
            "{label}"
        );
        assert!(!data.to_string().contains("is gone"), "{label}: {data}");
    }
}

#[test]
fn a_file_whose_names_are_not_read_is_named() {
    let long = format!(
        "export {{ k }} from \"./a\";\n{}",
        "// a line of a long comment that goes\n".repeat(120_000)
    );
    let root = repo(
        "unread",
        &[("src/a.ts", K), ("src/index.ts", &long)],
        &[("src/index.ts", &format!("{long}export const z = 1;\n"))],
    );
    let r = skim(&root, &["blast", "--base", "HEAD", "--json"]);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let row = v["data"]["lost"]["unknown"][0].to_string();
    assert!(row.contains("src/index.ts"), "{row}");
    assert!(row.contains("its text could not be read"), "{row}");
    assert_eq!(r.code, 1);
    let text = skim(&root, &["blast", "--base", "HEAD"]).stdout;
    assert!(!text.contains("none found"), "{text}");
}

/// A file outside the index on both sides raises no level; one line counts them, and only where such a file may have
/// lost names is "none found" not said.
#[test]
fn files_outside_the_index_are_counted_and_raise_no_level() {
    let rules = (".skim-rules.yaml", "exclude: ['^gen/']\n");
    let c = "int f(void) { return 1; }\n";
    // label, path, its base and head text, whether nothing is found
    let cases = [
        (
            "ts",
            "gen/a.ts",
            "export const g = 1;\nexport const h = 1;\n",
            "export const g = 1;\n",
            false,
        ),
        ("ts-gone", "gen/a.ts", K, "-", false),
        ("py", "gen/a.py", PY, "K = 1\n", false),
        ("rs", "gen/a.rs", RS, "-", false),
        ("rs-edit", "gen/a.rs", RS, "pub fn z() {}\n", false),
        (
            "test-path",
            "gen/a.test.ts",
            K,
            "export const z = 1;\n",
            false,
        ),
        ("new", "gen/a.ts", "", K, true),
        ("c", "gen/a.c", c, "int g(void) { return 1; }\n", true),
        ("c-gone", "gen/a.c", c, "-", true),
        ("text", "notes.txt", "a\n", "b\n", true),
    ];
    let mut bad = Vec::new();
    for (label, path, old, new, nothing) in cases {
        let mut base = vec![rules, ("src/a.ts", K), ("gen/keep.h", c)];
        if !old.is_empty() {
            base.push((path, old));
        }
        let root = repo(&format!("outside-{label}"), &base, &[(path, new)]);
        let r = skim(&root, &["blast", "--base", "HEAD", "--json"]);
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        let lost = &v["data"]["lost"];
        let text = skim(&root, &["blast", "--base", "HEAD"]).stdout;
        for (what, ok) in [
            ("exit code", r.code == 0),
            ("count", lost["outsideIndex"]["count"] == 1),
            (
                "files",
                lost["outsideIndex"]["files"] == serde_json::json!([path]),
            ),
            ("no row", lost["unknown"] == serde_json::json!([])),
            (
                "line",
                text.contains("outside the index: 1 changed file(s), not read"),
            ),
            ("path in text", !text.contains(path)),
            ("none found", text.contains("none found") == nothing),
            ("unread", lost["counts"]["unread"] == i32::from(!nothing)),
        ] {
            if !ok {
                bad.push(format!("CASE {label}: {what}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    // all of them in one line, every path in the data
    let files: Vec<String> = (0..30).map(|i| format!("gen/f{i:02}.c")).collect();
    let mut base = vec![rules, ("src/a.ts", K)];
    base.extend(files.iter().map(|f| (f.as_str(), c)));
    let head: Vec<(&str, &str)> = files.iter().map(|f| (f.as_str(), "-")).collect();
    let root = repo("outside-many", &base, &head);
    let text = skim(&root, &["blast", "--base", "HEAD"]).stdout;
    assert!(
        text.contains("outside the index: 30 changed file(s), not read"),
        "{text}"
    );
    let r = skim(&root, &["blast", "--base", "HEAD", "--json"]);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(
        v["data"]["lost"]["outsideIndex"]["files"],
        serde_json::json!(files)
    );
}

/// A changed file that only one index has keeps its row and its level, and may have lost names.
#[test]
fn a_changed_file_that_one_index_leaves_out_is_not_said_to_have_lost_nothing() {
    let root = repo(
        "one-sided",
        &[("src/a.ts", K), ("src/b.ts", K)],
        &[
            ("src/b.ts", "export const z = 1;\n"),
            (".skim-rules.yaml", "exclude: ['src/b\\.ts$']\n"),
        ],
    );
    let r = skim(&root, &["blast", "--base", "HEAD"]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(!r.stdout.contains("none found"), "{}", r.stdout);
    assert!(
        r.stdout
            .contains("src/b.ts: the index of the head does not have this file"),
        "{}",
        r.stdout
    );
}

fn leak(t: String) -> &'static str {
    t.leak()
}

/// "exports" and "module" are the module's own only where no scope around the use binds the name.
#[test]
fn exports_is_judged_by_its_scope() {
    let (named, default) = (named(), default());
    let hidden = named.replace("export ", "");
    let by_name = leak(user("import { run } from \"./a\";"));
    let by_default = leak(user("import run from \"./a\";"));
    let mut cases: Vec<Case> = Vec::new();
    // what stands beside a function that loses its export says nothing of it
    for (label, beside) in [
        (
            "variable",
            "export function scan(p: any): string[] {\n  const exports = p.exports;\n  return Object.keys(exports);\n}\n",
        ),
        (
            "parameter",
            "export function scan(exports: any): string[] {\n  return Object.keys(exports);\n}\n",
        ),
        (
            "destructured",
            "export function scan({ exports }: any): string[] {\n  return Object.keys(exports);\n}\n",
        ),
        (
            "imported",
            "import { exports } from \"./p\";\nexport const n = Object.keys(exports);\n",
        ),
        (
            "call",
            "declare function fill(x: any): void;\ndeclare const exports: any;\nfill(exports);\n",
        ),
    ] {
        for (who, u, code) in [("used", by_name, 2), ("unused", K, 1)] {
            cases.push((
                leak(format!("{label}-{who}")),
                vec![
                    ("src/a.ts", leak(format!("{named}{beside}"))),
                    ("src/u.ts", u),
                ],
                vec![("src/a.ts", leak(format!("{hidden}{beside}")))],
                Want(
                    code,
                    "exportedSymbols",
                    &["src/a.ts:run", "no longer exported"],
                ),
            ));
        }
    }
    let scan = "export function scan(p: any): string[] {\n  const exports = p.exports;\n  return Object.keys(exports);\n}\n";
    cases.push((
        "default-to-named",
        vec![
            ("src/a.ts", leak(format!("{default}{scan}"))),
            ("src/u.ts", by_default),
        ],
        vec![("src/a.ts", leak(format!("{named}{scan}")))],
        Want(2, "exportedSymbols", &["src/a.ts:run", "default"]),
    ));
    cases.push((
        "only-the-variable",
        vec![
            ("src/a.ts", leak(format!("{named}{scan}"))),
            ("src/u.ts", by_name),
        ],
        vec![(
            "src/a.ts",
            leak(format!(
                "{named}{}",
                scan.replace("keys(exports)", "keys(exports || {})")
            )),
        )],
        Want(0, "none", &[]),
    ));
    let f = "function gone(a) {\n  return a;\n}\nfunction keep(a) {\n  return a + 1;\n}\n";
    let js = |t: &str| leak(format!("{f}{t}\n"));
    let local = "function other(p) {\n  const exports = p;\n  return exports;\n}";
    let lost: &[&str] = &["src/a.js:gone"];
    for (label, b, h, want) in [
        (
            "local-beside-module",
            format!("{local}\nmodule.exports = {{ gone, keep }};"),
            format!("{local}\nmodule.exports = {{ keep }};"),
            Want(1, "exportedSymbols", lost),
        ),
        (
            "alias",
            "var exports = module.exports = {};\nexports.gone = gone;\nexports.keep = keep;".into(),
            "var exports = module.exports = {};\nexports.keep = keep;".into(),
            Want(1, "exportedSymbols", lost),
        ),
        (
            "wrapper-name",
            "(function (exports) {\n  exports.gone = gone;\n  exports.keep = keep;\n})(exports);"
                .into(),
            "(function (exports) {\n  exports.keep = keep;\n})(exports);".into(),
            Want(1, "exportedSymbols", lost),
        ),
        (
            "wrapper-body",
            "(function (exports) {\n  const n = 1;\n  exports.keep = () => n;\n})(exports);".into(),
            "(function (exports) {\n  const n = 2;\n  exports.keep = () => n;\n})(exports);".into(),
            Want(0, "none", &[]),
        ),
        (
            "fill-same",
            "keep(exports);\nexports.gone = gone;".into(),
            "keep(exports);\nexports.gone = gone;\nkeep(2);".into(),
            Want(0, "none", &[]),
        ),
        (
            "fill-changed",
            "keep(exports);".into(),
            "keep(exports, 1);".into(),
            Want(1, "unknown", &["src/a.js"]),
        ),
    ] {
        cases.push((
            label,
            vec![("src/a.js", js(&b))],
            vec![("src/a.js", js(&h))],
            want,
        ));
    }
    cases.push((
        "ambient",
        vec![("src/a.ts", "declare const module: any;\nfunction gone(): number {\n  return 1;\n}\nfunction keep(): number {\n  return 2;\n}\nmodule.exports = { gone, keep };\n")],
        vec![("src/a.ts", "declare const module: any;\nfunction gone(): number {\n  return 1;\n}\nfunction keep(): number {\n  return 2;\n}\nmodule.exports = { keep };\n")],
        Want(1, "exportedSymbols", &["src/a.ts:gone"]),
    ));
    run("scope", &cases);
}

/// Whether "import { f }" finds a name of module.exports depends on the loader: the level of a lost export stays.
#[test]
fn an_export_that_becomes_commonjs_keeps_the_level_of_a_loss() {
    let f = "function run(a) {\n  return a * 9;\n}\n";
    let (base, head) = (
        format!("export {f}"),
        format!("{f}module.exports = {{ run }};\n"),
    );
    let mut bad = Vec::new();
    for (label, u, want) in [
        ("cjs-used", leak(user("import { run } from \"./a\";")), 2),
        ("cjs-unused", K, 1),
    ] {
        let (code, lost, data) = blast(
            &format!("to-{label}"),
            &[("src/a.js", &base), ("src/u.ts", u)],
            &[("src/a.js", &head)],
        );
        let rows = data["symbols"].as_array().unwrap();
        let row = rows.iter().find(|s| s["target"] == "src/a.js:run");
        let reasons = row.map(|r| r["reasons"].to_string()).unwrap_or_default();
        if code != want
            || !reasons.contains("no longer exported")
            || !reasons.contains("module.exports")
        {
            bad.push(format!(
                "CASE {label}: exit {code}, not {want}: {reasons} {lost}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Text between tags is no code, whatever it looks like.
#[test]
fn a_change_of_jsx_text_changes_no_export() {
    let mut cases: Vec<Case> = Vec::new();
    for (n, text) in [
        "see https://a.example/b",
        "a ` tick",
        "a /** note",
        "sad :(",
        "it's {\"{\"}",
    ]
    .iter()
    .enumerate()
    {
        for (kind, export, import) in [
            (
                "default",
                "export default Page;",
                "import Page from \"./Page\";",
            ),
            (
                "named",
                "export { Page };",
                "import { Page } from \"./Page\";",
            ),
        ] {
            // brackets close on the line of the text
            let short = |t: &str| {
                leak(format!(
                    "function Page() {{ return <p>{t}</p>; }}\n{export}\n"
                ))
            };
            cases.push((
                leak(format!("short-{n}-{kind}")),
                vec![
                    ("src/Page.tsx", short("see the docs")),
                    (
                        "src/u.tsx",
                        leak(format!(
                            "{import}\nexport function show() {{\n  return <Page />;\n}}\n"
                        )),
                    ),
                ],
                vec![("src/Page.tsx", short(text))],
                Want(0, "none", &[]),
            ));
            for ext in ["tsx", "jsx", "js"] {
                let page = |t: &str| {
                    leak(format!(
                        "function Page() {{\n  return <p>{t}</p>;\n}}\n{export}\n"
                    ))
                };
                let file = leak(format!("src/Page.{ext}"));
                cases.push((
                    leak(format!("{n}-{kind}-{ext}")),
                    vec![
                        (file, page("see the docs")),
                        (
                            "src/u.tsx",
                            leak(format!(
                                "{import}\nexport function show() {{\n  return <Page />;\n}}\n"
                            )),
                        ),
                    ],
                    vec![(file, page(text))],
                    Want(0, "none", &[]),
                ));
            }
        }
    }
    // the text stands before brackets of its own line, or inside those of several
    for (n, text) in ["see https://a.example/b", "a /** note", "sad :("]
        .iter()
        .enumerate()
    {
        for (how, before, after) in [
            (
                "line",
                "function Page() { return <p title=\"x\">",
                "</p>; }",
            ),
            (
                "lines",
                "function Page() {\n  return (\n    <p title=\"x\">",
                "</p>\n  );\n}",
            ),
            (
                "call",
                "const Page = wrap(<p>",
                "</p>);\nfunction wrap(x: any) {\n  return () => x;\n}",
            ),
        ] {
            let page = |t: &str| leak(format!("{before}{t}{after}\nexport default Page;\n"));
            cases.push((
                leak(format!("{how}-{n}")),
                vec![
                    ("src/Page.tsx", page("see the docs")),
                    ("src/u.tsx", "import Page from \"./Page\";\nexport function show() {\n  return <Page />;\n}\n"),
                ],
                vec![("src/Page.tsx", page(text))],
                Want(0, "none", &[]),
            ));
        }
    }
    run("jsx", &cases);
}

/// A syntax error matters inside an export statement or when it is new, and then only for names that are missing.
#[test]
fn a_syntax_error_hides_no_loss_and_invents_none() {
    let (named, default) = (named(), default());
    let old = "const broken = ;\n";
    let two = |n: &str| format!("{RUN}export {{ run as x{n} }};\n");
    let by_default = leak(user("import run from \"./a\";"));
    let by_name = leak(user("import { run } from \"./a\";"));
    let a = |t: String| ("src/a.ts", leak(t));
    run(
        "syntax",
        &[
            (
                "old-kind",
                vec![a(format!("{default}{old}")), ("src/u.ts", by_default)],
                vec![a(format!("{named}{old}"))],
                Want(2, "exportedSymbols", &["src/a.ts:run", "default"]),
            ),
            (
                "old-gone",
                vec![a(format!("{named}{old}")), ("src/u.ts", by_name)],
                vec![a(old.to_string())],
                Want(2, "exportedSymbols", &["src/a.ts:run"]),
            ),
            (
                "old-body",
                vec![a(format!("{named}{old}")), ("src/u.ts", by_name)],
                vec![a(format!("{named}{old}").replace("+ 4", "+ 5"))],
                Want(0, "none", &[]),
            ),
            (
                "new-elsewhere",
                vec![a(format!("{named}{K}")), ("src/u.ts", by_name)],
                vec![a(format!("{named}{K}{old}"))],
                Want(0, "none", &[]),
            ),
            (
                "new-in-export",
                vec![a(two(", run as z"))],
                vec![a(two(", run as"))],
                Want(1, "unknown", &["src/a.ts"]),
            ),
        ],
    );
}

/// A key of a default object is no symbol of the index: one that goes is named, and whether it is missed is not known.
#[test]
fn a_key_that_leaves_a_default_object_is_named() {
    let f = "function f(): number {\n  return 1;\n}\nfunction q(): number {\n  return 2;\n}\nconst more = { q };\n";
    let m = |t: &str| leak(format!("{f}export default {t};\n"));
    let u = "import m from \"./a\";\nexport const k = m.q();\n";
    let case = |label: &'static str, b: &str, h: &str, want: Want<'static>| -> Case<'static> {
        (
            label,
            vec![("src/a.ts", m(b)), ("src/u.ts", u)],
            vec![("src/a.ts", m(h))],
            want,
        )
    };
    run(
        "object",
        &[
            case(
                "gone",
                "{ f, q }",
                "{ q }",
                Want(1, "unknown", &["src/a.ts", "f"]),
            ),
            case(
                "typed",
                "{ f, q } as const",
                "{ q } as const",
                Want(1, "unknown", &["src/a.ts", "f"]),
            ),
            case("new", "{ q }", "{ f, q }", Want(0, "none", &[])),
            case("value", "{ f: 1, q }", "{ f: 2, q }", Want(0, "none", &[])),
            case(
                "order",
                "{ f, q }",
                "{\n  q,\n  \"f\": f,\n}",
                Want(0, "none", &[]),
            ),
            case(
                "spread",
                "{ q, ...more }",
                "{ q }",
                Want(1, "unknown", &["src/a.ts"]),
            ),
        ],
    );
}

/// TypeScript gives a type and a value one name: each is an export of its own.
#[test]
fn a_type_and_a_value_of_one_name_are_two_exports() {
    let t = "export interface Box {\n  a: number;\n}\nexport const Box = { a: 1 };\n";
    let u = "import { Box } from \"./a\";\nexport const n = Box.a;\n";
    let gone = t.replace("export const", "const");
    let noted = format!("// note\n{t}");
    let mut bad = Vec::new();
    for (label, head, lost_value) in [("entries", &gone, true), ("entries-same", &noted, false)] {
        let (code, lost, _) = blast(
            &format!("two-{label}"),
            &[("src/a.ts", t), ("src/u.ts", u)],
            &[("src/a.ts", head)],
        );
        let named = lost["exportedSymbols"].to_string().contains("src/a.ts:4");
        if (code > 0) != lost_value || named != lost_value {
            bad.push(format!(
                "CASE {label}: exit {code}, value listed {named}: {lost}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Rust: a re-export gives the moved item only under the conditions it had, on the whole way from the crate root.
#[test]
fn a_moved_item_is_kept_only_under_equal_conditions() {
    let lib = |a: &str, b: &str| {
        format!("{a}pub mod a;\n{b}pub mod b;\npub fn go() -> i32 {{\n    a::run(1)\n}}\n")
    };
    let (unix, windows) = ("#[cfg(unix)]\n", "#[cfg(windows)]\n");
    let head_b = |own: &str, item: &str| format!("{own}pub const B: i32 = 1;\n{item}{RS}");
    let pass = "pub use crate::b::run;\n";
    // label, lib.rs, a.rs at base, a.rs and b.rs at head, exit code, whether the old place keeps it
    let cases = [
        (
            "none",
            lib("", ""),
            RS.to_string(),
            pass.to_string(),
            head_b("", ""),
            0,
            Some(true),
        ),
        (
            "equal",
            lib("", ""),
            format!("{unix}{RS}"),
            pass.to_string(),
            head_b("", unix),
            0,
            Some(true),
        ),
        (
            "other",
            lib("", ""),
            format!("{unix}{RS}"),
            pass.to_string(),
            head_b("", windows),
            2,
            None,
        ),
        (
            "new",
            lib("", ""),
            RS.to_string(),
            pass.to_string(),
            head_b("", unix),
            2,
            None,
        ),
        (
            "mod-line",
            lib("", windows),
            RS.to_string(),
            pass.to_string(),
            head_b("", ""),
            2,
            None,
        ),
        (
            "mod-line-equal",
            lib(unix, unix),
            RS.to_string(),
            pass.to_string(),
            head_b("", ""),
            0,
            Some(true),
        ),
        (
            "file",
            lib("", ""),
            RS.to_string(),
            pass.to_string(),
            head_b("#![cfg(windows)]\n", ""),
            2,
            None,
        ),
        (
            "doc",
            lib("", ""),
            RS.to_string(),
            pass.to_string(),
            head_b("#![allow(dead_code)]\n", "#[inline]\n"),
            0,
            Some(true),
        ),
    ];
    let mut bad = Vec::new();
    for (label, lib, base_a, head_a, head_b, code, keeps) in &cases {
        let (got, lost, _) = blast(
            &format!("cond-{label}"),
            &[
                ("src/lib.rs", lib),
                ("src/a.rs", base_a),
                ("src/b.rs", "pub const B: i32 = 1;\n"),
            ],
            &[("src/a.rs", head_a), ("src/b.rs", head_b)],
        );
        let row = &lost["moved"]["symbols"][0];
        if got != *code
            || row["oldPathKeepsIt"] != keeps.map_or(Value::Null, Value::Bool)
            || !row.is_object()
        {
            bad.push(format!(
                "CASE {label}: exit {got}, not {code}; keeps {}, not {keeps:?}: {lost}",
                row["oldPathKeepsIt"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Forms the readers of Rust and Python text took for something else.
#[test]
fn strings_and_the_word_exports_change_nothing_in_rust_and_python() {
    let rs = |t: &str| {
        leak(format!(
            "mod a;\npub fn t() -> usize {{\n    {t}\n}}\npub use a::run;\n"
        ))
    };
    let py = |t: &str| {
        leak(format!(
            "from .a import run\nT = {t}\n__all__ = [\"run\", \"h\"]\n\n\ndef h():\n    return 1\n"
        ))
    };
    let gone = "from .a import run\nT = f\"{dict(a=1)[\"a(\"]}\"\n__all__ = [\"run\"]\n\n\ndef h():\n    return 1\n";
    let word_rs = leak(format!(
        "{RS}fn walk(exports: i32) -> i32 {{\n    walk(exports)\n}}\n"
    ));
    let word_py = leak(format!("{PY}\n\nexports = [run]\nprint(exports)\n"));
    let mut cases: Vec<Case> = vec![
        (
            "word-rust",
            vec![
                ("src/a.rs", word_rs),
                ("src/lib.rs", "mod a;\npub use a::*;\n"),
            ],
            vec![("src/lib.rs", "mod a;\npub use a::run;\n")],
            Want(0, "none", &[]),
        ),
        (
            "word-python",
            vec![
                ("pkg/a.py", word_py),
                ("pkg/__init__.py", "from .a import *\n"),
            ],
            vec![("pkg/__init__.py", "from .a import run, exports\n")],
            Want(0, "none", &[]),
        ),
        (
            "raw-c-gone",
            vec![
                ("src/a.rs", RS),
                ("src/lib.rs", rs("cr\"\\\".count_bytes()")),
            ],
            vec![(
                "src/lib.rs",
                "mod a;\npub fn t() -> usize {\n    cr\"\\\".count_bytes()\n}\n",
            )],
            Want(1, "reexports", &["run"]),
        ),
        (
            "f-string-gone",
            vec![
                ("pkg/a.py", PY),
                ("pkg/__init__.py", py("f\"{dict(a=1)[\"a(\"]}\"")),
            ],
            vec![("pkg/__init__.py", gone)],
            Want(
                1,
                "exportedSymbols",
                &["pkg/__init__.py:h", "no longer in __all__"],
            ),
        ),
    ];
    for (label, t) in [
        ("raw-c", "cr\"\\\".count_bytes()"),
        ("raw-c-hash", "cr#\"{\"\\\"#.count_bytes()"),
        ("c", "c\"{\".count_bytes()"),
    ] {
        cases.push((
            label,
            vec![("src/a.rs", RS), ("src/lib.rs", rs("1"))],
            vec![("src/lib.rs", rs(t))],
            Want(0, "none", &[]),
        ));
    }
    for (label, t) in [
        ("f-same-quotes", "f\"{dict(a=1)[\"a(\"]}\""),
        ("f-nested", "f\"{f\"{\"(\"}\"}\""),
        ("f-braces", "f\"{{(\""),
        ("f-format", "f\"{1:{\">\"}{10}} (\""),
        ("f-triple", "f\"\"\"{\n  \"a(\"\n} [\"\"\""),
        ("rf", "rf\"\\{\"(\"}\""),
    ] {
        cases.push((
            label,
            vec![("pkg/a.py", PY), ("pkg/__init__.py", py("1"))],
            vec![("pkg/__init__.py", py(t))],
            Want(0, "none", &[]),
        ));
    }
    run("text", &cases);
}

/// The names of a file are read once: the work grows with the file, not with its square.
#[test]
fn a_file_with_many_exports_is_read_once() {
    let many: String = (0..2000)
        .map(|i| format!("export function f{i}(a: number): number {{\n  return a + {i};\n}}\n"))
        .collect();
    let started = std::time::Instant::now();
    let (code, lost, _) = blast(
        "many",
        &[
            ("src/a.ts", &many),
            (
                "src/u.ts",
                "import { f1 } from \"./a\";\nexport const n = f1(1);\n",
            ),
        ],
        &[("src/a.ts", &many.replace("a + 500;", "a + 5000;"))],
    );
    let took = started.elapsed().as_secs();
    assert!(
        code == 0 && took < 30,
        "\nCASE many: exit {code}, {took} s: {lost}"
    );
}

/// A default export that is an expression has no symbol: the same text in one new file may be it, and that is all that is
/// known. The level is that of a default export that is gone.
#[test]
fn a_default_value_whose_file_is_renamed_is_not_called_lost() {
    let v =
        "class Mailer {\n  send(): number {\n    return 1;\n  }\n}\nexport default new Mailer();\n";
    let other = v.replace("new Mailer()", "new Mailer().send()");
    let u = "import mailer from \"./a\";\nexport const n = mailer.send();\n";
    let mut bad = Vec::new();
    for (who, user) in [("used", u), ("unused", K)] {
        let base = [("src/a.ts", v), ("src/u.ts", user)];
        let level = blast(&format!("value-{who}-gone"), &base, &[("src/a.ts", "-")]).0;
        for (label, head, known) in [
            ("none", vec![("src/a.ts", "-")], true),
            ("one", vec![("src/a.ts", "-"), ("src/b.ts", v)], false),
            (
                "two",
                vec![("src/a.ts", "-"), ("src/b.ts", v), ("src/c.ts", v)],
                true,
            ),
            (
                "other",
                vec![("src/a.ts", "-"), ("src/b.ts", other.as_str())],
                true,
            ),
        ] {
            let (code, lost, _) = blast(&format!("value-{who}-{label}"), &base, &head);
            let gone = lost["exportedSymbols"]
                .to_string()
                .contains("src/a.ts:default");
            let row = lost["unknown"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["target"] == "src/a.ts:default");
            let said = row.is_some_and(|r| r["why"].as_str().unwrap().contains("src/b.ts"));
            if code != level || gone != known || said == known {
                bad.push(format!("CASE {who}-{label}: exit {code}, gone alone {level}; listed as lost {gone}, named as not known {said}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// A default value has no symbol, so its users are read from the imports of the files that name its file.
#[test]
fn users_of_a_lost_default_value_are_counted() {
    let v = "class Mailer {\n  send(): number {\n    return 1;\n  }\n}\nexport const k = 1;\nexport default new Mailer();\n";
    let kept = v.replace("export default new Mailer();\n", "");
    let forms = [
        (
            "import",
            "import m from \"./a\";\nexport const n = m.send();\n",
            2,
            Some(1),
        ),
        (
            "import-as",
            "import { default as m } from \"./a\";\nexport const n = m.send();\n",
            2,
            Some(1),
        ),
        ("reexport", "export { default } from \"./a\";\n", 2, Some(1)),
        (
            "reexport-as",
            "export { default as m } from \"./a\";\n",
            2,
            Some(1),
        ),
        ("named-only", "export const other = 2;\n", 1, Some(0)),
        (
            "namespace",
            "import * as a from \"./a\";\nexport const n = a.default.send();\n",
            1,
            None,
        ),
        (
            "dynamic",
            "export const n = () => import(\"./a\");\n",
            1,
            None,
        ),
    ];
    let mut bad = Vec::new();
    for (form, user, level, users) in forms {
        for (how, head) in [
            ("gone", vec![("src/a.ts", "-")]),
            ("kept", vec![("src/a.ts", kept.as_str())]),
            ("renamed", vec![("src/a.ts", "-"), ("src/b.ts", v)]),
        ] {
            let (code, lost, _) = blast(
                &format!("users-{form}-{how}"),
                &[("src/a.ts", v), ("src/u.ts", user)],
                &head,
            );
            let group = if how == "renamed" {
                "unknown"
            } else {
                "exportedSymbols"
            };
            let row = lost[group]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["target"] == "src/a.ts:default")
                .cloned()
                .unwrap_or_default();
            let said = row.to_string();
            let counted =
                how == "renamed" || row["users"] == users.map_or(Value::Null, Value::from);
            let open = said.contains("src/u.ts") && said.contains("not known");
            if code != level || !row.is_object() || !counted || users.is_none() && !open {
                bad.push(format!(
                    "CASE {form}-{how}: exit {code}, not {level}; {said}"
                ));
            }
        }
    }
    // the file is named for its other export only
    let (code, lost, _) = blast(
        "users-other-name",
        &[
            ("src/a.ts", v),
            (
                "src/u.ts",
                "import { k } from \"./a\";\nexport const n = k;\n",
            ),
        ],
        &[("src/a.ts", &kept)],
    );
    if code != 1 {
        bad.push(format!("CASE other-name: exit {code}, not 1: {lost}"));
    }
    // passed on under one name, or taken by a test only
    for (label, file, user, level, users) in [
        (
            "star-as",
            "src/u.ts",
            "export * as m from \"./a\";\n",
            1,
            Value::Null,
        ),
        (
            "only-test",
            "test/a.test.ts",
            "import m from \"../src/a\";\nm.send();\n",
            2,
            Value::from(1),
        ),
    ] {
        let (code, lost, _) = blast(
            &format!("users-{label}"),
            &[("src/a.ts", v), (file, user)],
            &[("src/a.ts", &kept)],
        );
        let row = &lost["exportedSymbols"][0];
        if code != level || row["users"] != users {
            bad.push(format!("CASE {label}: exit {code}, not {level}: {lost}"));
        }
    }
    // one line may import several files, or one file by two specifiers
    let other = "export default 5;\nexport const o = 1;\n";
    for (label, import, level, users) in [
        (
            "line-other-first",
            "import x from \"./k\"; import { k } from \"./a\";",
            1,
            Value::from(0),
        ),
        (
            "line-other-last",
            "import { k } from \"./a\"; import x from \"./k\";",
            1,
            Value::from(0),
        ),
        (
            "line-this-first",
            "import m from \"./a\"; import { o } from \"./k\";",
            2,
            Value::from(1),
        ),
        (
            "line-this-last",
            "import { o } from \"./k\"; import m from \"./a\";",
            2,
            Value::from(1),
        ),
        (
            "lines",
            "import {\n  default as m,\n  k,\n} from \"./a\";",
            2,
            Value::from(1),
        ),
        (
            "two-lines",
            "import { k } from \"./a\";\nimport m from \"./a\";",
            2,
            Value::from(1),
        ),
        (
            "specifier-first",
            "import m from \"./a\"; import { k } from \"./a.js\";",
            2,
            Value::from(1),
        ),
        (
            "specifier-second",
            "import { k } from \"./a\"; import m from \"./a.js\";",
            1,
            Value::Null,
        ),
    ] {
        let (code, lost, _) = blast(
            &format!("users-{label}"),
            &[
                ("src/a.ts", v),
                ("src/k.ts", other),
                ("src/u.ts", &format!("{import}\nexport const n = 1;\n")),
            ],
            &[("src/a.ts", &kept)],
        );
        let row = &lost["exportedSymbols"][0];
        let open = !users.is_null() || row.to_string().contains("not known");
        if code != level || row["users"] != users || !open {
            bad.push(format!("CASE {label}: exit {code}, not {level}: {lost}"));
        }
    }
    // two files take it
    let u = "import m from \"./a\";\nexport const n = m.send();\n";
    let (code, lost, _) = blast(
        "users-two",
        &[("src/a.ts", v), ("src/u.ts", u), ("src/w.ts", u)],
        &[("src/a.ts", &kept)],
    );
    if code != 2 || lost["exportedSymbols"][0]["users"] != 2 {
        bad.push(format!("CASE two: exit {code}: {lost}"));
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Text that reads like an export proves none: the default export is gone, and a file uses it.
#[test]
fn jsx_text_hides_no_loss() {
    let mut cases: Vec<Case> = Vec::new();
    for (n, text) in [
        "module.exports = Page;",
        "exports.Page = Page;",
        "export default Page;",
    ]
    .iter()
    .enumerate()
    {
        for (how, open, close) in [
            ("short", "function Page() { return <p>", "</p>; }"),
            (
                "lines",
                "function Page() {\n  return (\n    <p>\n",
                "\n    </p>\n  );\n}",
            ),
        ] {
            let page = |export: &str| leak(format!("{open}{text}{close}\n{export}"));
            cases.push((
                leak(format!("{how}-{n}")),
                vec![
                    ("src/Page.tsx", page("export default Page;\n")),
                    ("src/u.tsx", "import Page from \"./Page\";\nexport function show() {\n  return <Page />;\n}\n"),
                ],
                vec![("src/Page.tsx", page(""))],
                Want(2, "exportedSymbols", &["src/Page.tsx:Page"]),
            ));
        }
    }
    run("hides", &cases);
}

/// A changed file can be in the index and still have no text of its own: a link says only where it points.
#[cfg(unix)]
#[test]
fn a_file_that_became_a_link_is_named_as_not_read() {
    let root = repo("link", &[("src/a.ts", K)], &[("src/real.ts", K)]);
    std::fs::remove_file(root.join("src/a.ts")).unwrap();
    std::os::unix::fs::symlink("real.ts", root.join("src/a.ts")).unwrap();
    let r = skim(&root, &["blast", "--base", "HEAD", "--json"]);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let lost = &v["data"]["lost"];
    let row = lost["unknown"][0].to_string();
    assert!(
        row.contains("src/a.ts") && row.contains("its text could not be read"),
        "{lost}"
    );
    assert_eq!(lost["counts"]["unread"], 1, "{lost}");
    assert_eq!(r.code, 1);
}

/// "export =" gives the module as a whole: that it goes is said, and use through it is not known.
#[test]
fn a_lost_export_assignment_is_named() {
    let f = "function zapit(): number {\n  return 1;\n}\nfunction b2(): number {\n  return 2;\n}\n";
    let a = |t: &str| ("src/a.ts", leak(format!("{f}{t}")));
    let required = "import zapit = require(\"./a\");\nexport const n = zapit();\n";
    let default = "import zapit from \"./a\";\nexport const n = zapit();\n";
    let eq = "export = zapit;\n";
    let open: &[&str] = &["src/a.ts:", "export =", "src/u.ts", "not known"];
    let key: &[&str] = &["src/a.ts", "export =", "zapit"];
    let case = |label, base: &str, u, head: &str, want| -> Case<'static> {
        (label, vec![a(base), ("src/u.ts", u)], vec![a(head)], want)
    };
    run(
        "assign",
        &[
            case(
                "gone",
                eq,
                K,
                "",
                Want(1, "exportedSymbols", &["src/a.ts:", "export ="]),
            ),
            case(
                "gone-required",
                eq,
                required,
                "",
                Want(1, "exportedSymbols", open),
            ),
            case(
                "gone-default",
                eq,
                default,
                "",
                Want(1, "exportedSymbols", open),
            ),
            case(
                "value-gone",
                "export = new Date();\n",
                K,
                "",
                Want(1, "exportedSymbols", &["src/a.ts:", "export ="]),
            ),
            case(
                "to-default",
                eq,
                required,
                "export default zapit;\n",
                Want(1, "unknown", &["src/a.ts", "export ="]),
            ),
            case(
                "from-default",
                "export default b2;\n",
                K,
                "export = b2;\n",
                Want(1, "unknown", &["src/a.ts", "export ="]),
            ),
            case(
                "other",
                eq,
                required,
                "export = b2;\n",
                Want(1, "unknown", &["src/a.ts", "export ="]),
            ),
            case(
                "other-body",
                "export = { zapit() { return 1; } };\n",
                K,
                "export = { zapit() { return 2; } };\n",
                Want(0, "none", &[]),
            ),
            (
                "file-gone",
                vec![a(eq), ("src/u.ts", required)],
                vec![("src/a.ts", "-")],
                Want(1, "exportedSymbols", &["src/a.ts:", "export ="]),
            ),
            case(
                "same",
                eq,
                required,
                "// note\nexport = zapit;\n",
                Want(0, "none", &[]),
            ),
            case(
                "key-gone",
                "export = { zapit, b2 };\n",
                K,
                "export = { b2 };\n",
                Want(1, "unknown", key),
            ),
            case(
                "key-added",
                "export = { b2 };\n",
                K,
                "export = { zapit, b2 };\n",
                Want(0, "none", &[]),
            ),
            case(
                "key-order",
                "export = { zapit, b2 };\n",
                K,
                "export = {\n  b2,\n  zapit,\n};\n",
                Want(0, "none", &[]),
            ),
            case(
                "to-default-unused",
                eq,
                K,
                "export default zapit;\n",
                Want(1, "unknown", &["src/a.ts", "export ="]),
            ),
            (
                "body",
                vec![a(eq), ("src/u.ts", required)],
                vec![(
                    "src/a.ts",
                    leak(format!("{f}{eq}").replace("return 1", "return 3")),
                )],
                Want(0, "none", &[]),
            ),
        ],
    );
}

/// A name that is passed on brings every symbol of that name.
#[test]
fn a_named_reexport_gives_all_symbols_of_the_name() {
    let both = "export interface X {\n  a: number;\n}\nexport const X = { a: 1 };\n";
    let only_type = "export interface X {\n  a: number;\n}\n";
    let function =
        "export interface X {\n  a: number;\n}\nexport function X(): number {\n  return 1;\n}\n";
    let merged = "export function X(): number {\n  return 1;\n}\nexport namespace X {\n  export const k = 1;\n}\n";
    let star = "export * from \"./a\";\n";
    let case = |label, text, head| -> Case<'static> {
        (
            label,
            vec![("src/a.ts", text), ("src/index.ts", star)],
            vec![("src/index.ts", head)],
            Want(0, "none", &[]),
        )
    };
    let named = "export { X } from \"./a\";\n";
    let mut cases = vec![
        case("const", both, named),
        case("function", function, named),
        case("namespace", merged, named),
    ];
    for (label, head) in [
        ("type-list", "export type { X } from \"./a\";\n"),
        ("type-item", "export { type X } from \"./a\";\n"),
    ] {
        let mut c = case(label, both, head);
        c.3 = Want(1, "unknown", &["src/index.ts"]);
        cases.push(c);
    }
    cases.push((
        "type-used",
        vec![
            ("src/a.ts", both),
            ("src/index.ts", star),
            (
                "src/u.ts",
                "import { X } from \"./index\";\nexport const n = X.a;\n",
            ),
        ],
        vec![("src/index.ts", "export type { X } from \"./a\";\n")],
        Want(1, "unknown", &["src/index.ts"]),
    ));
    cases.push((
        "const-gone",
        vec![("src/a.ts", both), ("src/index.ts", star)],
        vec![("src/a.ts", only_type), ("src/index.ts", named)],
        Want(1, "exportedSymbols", &["src/a.ts:4"]),
    ));
    run("both", &cases);
}

/// What a file of the head passes on is read from the head: an unread part that only the base had says nothing of it.
#[test]
fn an_unread_part_of_the_base_does_not_hide_a_lost_star() {
    run(
        "stars",
        &[(
            "base-unread",
            vec![
                ("src/k.ts", K),
                ("src/a.js", "fill(exports);\n"),
                (
                    "src/index.ts",
                    "export * from \"./k\";\nexport * from \"./a.js\";\n",
                ),
            ],
            vec![
                ("src/a.js", "const z = 1;\n"),
                ("src/index.ts", "export * from \"./a.js\";\n"),
            ],
            Want(1, "unknown", &["src/index.ts", "every name of src/k.ts"]),
        )],
    );
}

/// The default export goes, and "export =" gives the same symbol: the loss keeps its level and says so.
#[test]
fn a_default_that_becomes_an_export_assignment_keeps_its_level() {
    let f = "function b2(): number {\n  return 2;\n}\n";
    let (base, head) = (
        format!("{f}export default b2;\n"),
        format!("{f}export = b2;\n"),
    );
    let mut bad = Vec::new();
    for (label, user, want) in [
        (
            "eq-used",
            "import b2 from \"./a\";\nexport const n = b2();\n",
            2,
        ),
        ("eq-unused", K, 1),
    ] {
        let (code, lost, data) = blast(
            &format!("default-{label}"),
            &[("src/a.ts", &base), ("src/u.ts", user)],
            &[("src/a.ts", &head)],
        );
        let rows = data["symbols"].as_array().unwrap();
        let row = rows.iter().find(|s| s["target"] == "src/a.ts:b2");
        let reasons = row.map(|r| r["reasons"].to_string()).unwrap_or_default();
        let told = lost["exportedSymbols"].to_string();
        let said = [&reasons, &told]
            .iter()
            .all(|s| s.contains("no longer the default export") && s.contains("export ="));
        let beside = lost["unknown"].to_string().contains("export =");
        if code != want || !said || !beside {
            bad.push(format!(
                "CASE {label}: exit {code}, not {want}: {reasons} {lost}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// The files behind a barrel are read in another way for each kind of head; the answer is one.
#[test]
fn a_barrel_is_told_the_same_for_every_kind_of_head() {
    let base = [
        ("src/a.ts", "export const a = 1;\n"),
        ("src/b.ts", "export * from \"./c\";\n"),
        (
            "src/c.ts",
            "export function c(): number {\n  return 1;\n}\n",
        ),
        ("src/d.js", "module.exports = { d: 1 };\n"),
        (
            "src/index.ts",
            "export * from \"./a\";\nexport * from \"./b\";\nexport * from \"./c\";\nexport * from \"./d.js\";\n",
        ),
    ];
    let mut bad = Vec::new();
    for (label, left, code) in [
        (
            "a",
            "export * from \"./b\";\nexport * from \"./c\";\nexport * from \"./d.js\";\n",
            1,
        ),
        (
            "c",
            "export * from \"./a\";\nexport * from \"./b\";\nexport * from \"./d.js\";\n",
            0,
        ),
    ] {
        let root = repo(&format!("heads-{label}"), &base, &[("src/index.ts", left)]);
        let ask = |args: &[&str]| {
            let r = skim(&root, args);
            let v: Value = serde_json::from_str(&r.stdout).unwrap_or_default();
            (r.code, v["data"]["lost"].clone())
        };
        let tree = ask(&["blast", "--base", "HEAD", "--json"]);
        let staged = ask(&["review", "--staged", "--json"]);
        git(&root, &["commit", "-qm", "feat: head"]);
        let commit = ask(&["blast", "--base", "HEAD~1", "--head", "HEAD", "--json"]);
        if tree.0 != code || !tree.1.is_object() || staged != tree || commit != tree {
            bad.push(format!(
                "CASE {label}: not {code}: tree {tree:?} staged {staged:?} commit {commit:?}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// The wrapper TypeScript writes for UMD hands its body to a parameter: names that leave exports there are named.
#[test]
fn a_name_lost_in_a_umd_wrapper_is_not_known() {
    let f = "  function zapit() { return 1; }\n  function b2() { return 2; }\n";
    let both = format!("{f}  exports.zapit = zapit;\n  exports.b2 = b2;\n");
    let one = format!("{f}  exports.b2 = b2;\n");
    let edit = both.replace("return 1", "return 3");
    let umd = |body: &str| {
        leak(format!(
            "(function (factory) {{\n  if (typeof module === \"object\" && typeof module.exports === \"object\") {{\n    var v = factory(require, exports);\n    if (v !== undefined) module.exports = v;\n  }} else if (typeof define === \"function\" && define.amd) {{\n    define([\"require\", \"exports\"], factory);\n  }}\n}})(function (require, exports) {{\n{body}}});\n"
        ))
    };
    let named = |body: &str| {
        leak(format!(
            "function make(require, exports) {{\n{body}}}\n(function (factory) {{\n  factory(require, exports);\n}})(make);\n"
        ))
    };
    let twice = |body: &str| {
        leak(format!(
            "(function (factory) {{\n  factory(require, exports);\n  factory(require, {{}});\n}})(function (require, exports) {{\n{body}}});\n"
        ))
    };
    let case = |label, base, head, want| -> Case<'static> {
        (
            label,
            vec![("src/m.js", base)],
            vec![("src/m.js", head)],
            want,
        )
    };
    run(
        "umd",
        &[
            case(
                "gone",
                umd(&both),
                umd(&one),
                Want(1, "unknown", &["src/m.js", "zapit"]),
            ),
            case("body", umd(&both), umd(&edit), Want(0, "none", &[])),
            case(
                "by-name",
                named(&both),
                named(&one),
                Want(1, "exportedSymbols", &["src/m.js", "zapit"]),
            ),
            case(
                "twice",
                twice(&both),
                twice(&one),
                Want(1, "exportedSymbols", &["src/m.js", "zapit"]),
            ),
        ],
    );
}

/// A new file has "the same" default value only when the functions in it are the same, too.
#[test]
fn a_default_value_with_another_body_is_not_the_same() {
    let m = |t: &str| {
        leak(format!(
            "import {{ memo }} from \"./memo\";\nexport default memo(function () {{ return \"{t}\"; }});\n"
        ))
    };
    let base = || {
        vec![
            (
                "src/memo.ts",
                "export function memo<T>(x: T): T {\n  return x;\n}\n",
            ),
            ("src/m.ts", m("old")),
            (
                "src/u.ts",
                "import d from \"./m\";\nexport const go = () => d();\n",
            ),
        ]
    };
    run(
        "same",
        &[
            (
                "other",
                base(),
                vec![("src/m.ts", "-"), ("src/n.ts", m("new"))],
                Want(
                    2,
                    "exportedSymbols",
                    &["src/m.ts:default", "default export removed"],
                ),
            ),
            (
                "equal",
                base(),
                vec![("src/m.ts", "-"), ("src/n.ts", m("old"))],
                Want(2, "unknown", &["src/m.ts:default", "src/n.ts"]),
            ),
            (
                "in-place",
                base(),
                vec![("src/m.ts", m("new"))],
                Want(0, "none", &[]),
            ),
        ],
    );
}

/// The top file of a crate may have any name: what lies above it is the same for the old and the new way.
#[test]
fn a_crate_root_of_any_name_keeps_a_moved_item() {
    let cargo = "[package]\nname = \"r\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\npath = \"src/core.rs\"\n";
    let base = || {
        vec![
            ("Cargo.toml", cargo),
            ("src/core.rs", "pub mod a;\npub mod b;\npub mod u;\n"),
            ("src/a.rs", RS),
            ("src/b.rs", "pub const B: i32 = 1;\n"),
            (
                "src/u.rs",
                "use crate::a::run;\npub fn go() -> i32 {\n    run(1)\n}\n",
            ),
        ]
    };
    let to = |cond: &str| leak(format!("pub const B: i32 = 1;\n{cond}{RS}"));
    let pass = "pub use crate::b::run;\n";
    let moved = vec![("src/a.rs", pass), ("src/b.rs", to(""))];
    let item = vec![("src/a.rs", pass), ("src/b.rs", to("#[cfg(windows)]\n"))];
    let mut module = moved.clone();
    module.push((
        "src/core.rs",
        "pub mod a;\n#[cfg(windows)]\npub mod b;\npub mod u;\n",
    ));
    let mut bad = Vec::new();
    for (label, head, want, keeps) in [
        ("moved", moved, 0, Some(true)),
        ("item-cfg", item, 2, None),
        ("module-cfg", module, 2, None),
    ] {
        let (code, lost, _) = blast(&format!("root-{label}"), &base(), &head);
        let row = &lost["moved"]["symbols"][0];
        if code != want || row["name"] != "run" || row["oldPathKeepsIt"].as_bool() != keeps {
            bad.push(format!("CASE {label}: exit {code}, not {want}: {row}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// The path of an import may hold a space.
#[test]
fn a_user_is_found_through_a_path_with_a_space() {
    run(
        "space",
        &[(
            "default",
            vec![
                ("src/my file.ts", "export default { a: 1 };\n"),
                (
                    "src/u.ts",
                    "import x from \"./my file\";\nexport const go = () => x.a;\n",
                ),
            ],
            vec![("src/my file.ts", K)],
            Want(2, "exportedSymbols", &["src/my file.ts:default"]),
        )],
    );
}

/// An exported name without a symbol that goes is not known.
#[test]
fn an_exported_name_without_a_symbol_is_named() {
    let o = ("src/o.ts", "export const v = 1;\n");
    let u = (
        "src/u.ts",
        "import { zobj } from \"./a\";\nexport const go = () => zobj.v;\n",
    );
    let a = "export import zobj = require(\"./o\");\nexport const w = 1;\n";
    run(
        "import",
        &[
            (
                "gone",
                vec![o, ("src/a.ts", a), u],
                vec![("src/a.ts", "export const w = 1;\n")],
                Want(1, "unknown", &["src/a.ts", "zobj"]),
            ),
            (
                "listed",
                vec![o, ("src/a.ts", a), u],
                vec![(
                    "src/a.ts",
                    "import zobj = require(\"./o\");\nexport { zobj };\nexport const w = 1;\n",
                )],
                Want(0, "none", &[]),
            ),
        ],
    );
}

/// A name that is told in another way gets no second row.
#[test]
fn a_lost_name_is_told_in_one_row() {
    let o = ("src/o.ts", "export const v = 1;\n");
    let mut bad = Vec::new();
    for (label, base, head) in [
        (
            "symbol",
            "export const w = 1;\nexport const zobj = 2;\n",
            "export const w = 1;\n",
        ),
        (
            "default",
            "export const w = 1;\nexport default { zobj: 1 };\n",
            "export const w = 1;\n",
        ),
        (
            "parts",
            "const all = { w: 1, zobj: 2 };\nexport const { w, zobj } = all;\n",
            "const all = { w: 1, zobj: 2 };\nexport const { w } = all;\n",
        ),
        (
            "reexport",
            "export const w = 1;\nexport { v } from \"./o\";\n",
            "export const w = 1;\n",
        ),
    ] {
        let (code, lost, _) = blast(
            &format!("once-{label}"),
            &[o, ("src/a.ts", base)],
            &[("src/a.ts", head)],
        );
        let rows: usize = GROUPS
            .iter()
            .map(|g| lost[*g].as_array().map_or(0, |a| a.len()))
            .sum();
        if code != 1 || rows != 1 {
            bad.push(format!("CASE {label}: exit {code}, {rows} rows: {lost}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Files that pass each other on in a circle: a search that was cut there says nothing of the next one.
#[test]
fn a_circle_of_files_gives_one_answer_in_any_order() {
    let v = ("src/v.ts", "export const v = 1;\n");
    let named = "export { v } from \"./v\";\n";
    let (p, q) = ("export * from \"./p\";\n", "export * from \"./q\";\n");
    let ring = "export * from \"./q\";\nexport * from \"./v\";\n";
    let mut cases: Vec<Case> = Vec::new();
    for (label, one, two) in [("pq", p, q), ("qp", q, p)] {
        for (far, files) in [
            (false, vec![("src/p.ts", ring), ("src/q.ts", p)]),
            (
                true,
                vec![
                    ("src/p.ts", ring),
                    ("src/q.ts", "export * from \"./r\";\n"),
                    ("src/r.ts", "export * from \"./s\";\n"),
                    ("src/s.ts", p),
                ],
            ),
        ] {
            let mut base = vec![v, ("src/one.ts", named), ("src/two.ts", named)];
            base.extend(files);
            let label = leak(format!("{label}{}", if far { "-far" } else { "" }));
            cases.push((
                label,
                base,
                vec![("src/one.ts", one), ("src/two.ts", two)],
                Want(0, "none", &[]),
            ));
        }
    }
    run("circle", &cases);
}

/// The exit code of a blast; None when it is not done in 60 s.
fn finishes(label: &str, base: &[(String, String)], head: &[(&str, &str)]) -> Option<i32> {
    let base: Vec<(&str, &str)> = base.iter().map(|(f, t)| (f.as_str(), t.as_str())).collect();
    let root = repo(label, &base, head);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_skim"))
        .args(["blast", "--base", "HEAD", "--json", "--root"])
        .arg(&*root)
        .current_dir(&*root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..600 {
        if let Some(s) = child.try_wait().unwrap() {
            return s.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    None
}

/// Barrels of barrels, and files that all name each other: every file is searched once for a name, not once for
/// every way to it. 40 of them have more ways than any machine can go, so a slow one is not taken for a fault.
#[test]
fn barrels_are_searched_once() {
    let z = (
        "src/z.ts".to_string(),
        "export const zed = 1;\n".to_string(),
    );
    let named = "export { zed } from \"./z\";\n";
    let layers = |n: usize| {
        let mut files = vec![z.clone()];
        for i in 0..n {
            for s in ["a", "b"] {
                let next = i + 1;
                let text = if next < n {
                    format!("export * from \"./a{next}\";\nexport * from \"./b{next}\";\n")
                } else {
                    format!("export const {s}_end = 1;\n")
                };
                files.push((format!("src/{s}{i}.ts"), text));
            }
        }
        let stars = "export * from \"./a0\";\nexport * from \"./b0\";\n";
        files.push(("src/index.ts".into(), format!("{stars}{named}")));
        finishes(&format!("layers-{n}"), &files, &[("src/index.ts", stars)])
    };
    let circle = |n: usize| {
        let mut files = vec![z.clone()];
        for i in 0..n {
            let others = (0..n).filter(|j| *j != i);
            let stars: String = others
                .map(|j| format!("export * from \"./m{j}\";\n"))
                .collect();
            files.push((
                format!("src/m{i}.ts"),
                format!("export const v{i} = 1;\n{stars}"),
            ));
        }
        let star = "export * from \"./m0\";\n";
        files.push(("src/index.ts".into(), format!("{star}{named}")));
        finishes(&format!("clique-{n}"), &files, &[("src/index.ts", star)])
    };
    let got = [layers(3), layers(40), circle(3), circle(40)];
    assert_eq!(
        got,
        [Some(1); 4],
        "layers of 3 and 40, circles of 3 and 40 files"
    );
}

/// Python passes names on in the order of its statements: a cut search says nothing of the next name there, too.
#[test]
fn a_cut_search_in_python_says_nothing_of_the_next_name() {
    let mut bad = Vec::new();
    for names in [["given", "gone"], ["gone", "given"]] {
        let base = names.map(|n| format!("from .{n} import {n}\n")).concat();
        for (one, two) in [
            ("p", "q"),
            ("q", "p"),
            ("p", "r"),
            ("r", "p"),
            ("q", "r"),
            ("r", "q"),
        ] {
            let label = format!("py-{}-{one}{two}", names[0]);
            let star = |f: &str| format!("from ..{f} import *\n");
            let base = base.replace("from .", "from ..");
            let (code, lost, _) = blast(
                &format!("ring-{label}"),
                &[
                    ("app/__init__.py", ""),
                    ("app/given.py", "def given():\n    return 1\n"),
                    ("app/gone.py", "def gone():\n    return 1\n"),
                    ("app/p.py", "from .q import *\nfrom .given import *\n"),
                    ("app/q.py", "from .r import *\n"),
                    ("app/r.py", "from .p import *\n"),
                    ("app/one/__init__.py", &base),
                    ("app/two/__init__.py", &base),
                ],
                &[
                    ("app/one/__init__.py", &star(one)),
                    ("app/two/__init__.py", &star(two)),
                ],
            );
            let mut rows: Vec<String> = GROUPS
                .iter()
                .flat_map(|g| lost[*g].as_array().into_iter().flatten())
                .map(|r| r["target"].as_str().unwrap_or("?").to_string())
                .collect();
            rows.sort();
            if code != 1 || rows != ["app/one/__init__.py:gone", "app/two/__init__.py:gone"] {
                bad.push(format!("CASE {label}: exit {code}: {rows:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Conditions are known only up to a file that is known to be the root of a crate: by its name, or by the manifest.
#[test]
fn the_root_of_a_crate_is_proven() {
    let package = |more: &str| {
        leak(format!(
            "[package]\nname = \"r\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}"
        ))
    };
    let core = package("[lib]\npath = \"src/core.rs\"\n");
    let two =
        package("[lib]\npath = \"src/core.rs\"\n[[bin]]\nname = \"p\"\npath = \"src/prog.rs\"\n");
    let user = "use crate::a::run;\npub fn go() -> i32 {\n    run(1)\n}\n";
    let mods = "pub mod a;\npub mod b;\npub mod u;\n";
    let windows = "pub mod a;\n#[cfg(windows)]\npub mod b;\npub mod u;\n";
    let pass = "pub use crate::b::run;\n";
    let to: &str = leak(format!("pub const B: i32 = 1;\n{RS}"));
    let empty = "pub const B: i32 = 1;\n";
    let q = |os: &str| leak(format!("#[cfg({os})]\n#[path = \"z.rs\"]\npub mod q;\n"));
    let one = [
        ("Cargo.toml", core),
        ("src/core.rs", mods),
        ("src/a.rs", RS),
        ("src/b.rs", empty),
        ("src/u.rs", user),
    ];
    let with = |more: &[(&'static str, &'static str)]| {
        let mut out: Vec<(&str, &str)> = one
            .iter()
            .filter(|(f, _)| more.iter().all(|m| m.0 != *f))
            .copied()
            .collect();
        out.extend(more);
        out
    };
    let moved = vec![("src/a.rs", pass), ("src/b.rs", to)];
    let and = |more: (&'static str, &'static str)| {
        let mut out = moved.clone();
        out.push(more);
        out
    };
    let beside = "#[cfg(windows)]\npub mod a;\n";
    let core_x = "pub mod a;\npub mod b;\npub mod u;\npub mod x;\n";
    let core_x_windows = "#[cfg(windows)]\npub mod a;\npub mod b;\npub mod u;\npub mod x;\n";
    let crates = |second: &'static str| {
        vec![
            ("Cargo.toml", "[workspace]\nmembers = [\"one\", \"two\"]\n"),
            ("one/Cargo.toml", core),
            ("one/src/core.rs", mods),
            ("one/src/a.rs", RS),
            ("one/src/b.rs", empty),
            ("one/src/u.rs", user),
            ("two/Cargo.toml", core),
            ("two/src/core.rs", second),
            ("two/src/a.rs", "pub fn other() -> i32 {\n    1\n}\n"),
            ("two/src/b.rs", empty),
            ("two/src/u.rs", empty),
        ]
    };
    let far = vec![("one/src/a.rs", pass), ("one/src/b.rs", to)];
    let mut far_windows = far.clone();
    far_windows.push(("one/src/core.rs", windows));
    let path = vec![
        ("src/lib.rs", q("unix")),
        ("src/z.rs", "pub mod a;\npub mod b;\n"),
        ("src/a.rs", RS),
        ("src/b.rs", empty),
    ];
    let through = "pub use super::b::run;\n";
    let lib = |a: &str| leak(format!("{a}pub mod a;\npub mod b;\npub mod u;\n"));
    let named = |a: &str| {
        vec![
            ("src/lib.rs", lib(a)),
            ("src/a.rs", RS),
            ("src/b.rs", empty),
            ("src/u.rs", user),
        ]
    };
    let unix = "#[cfg(unix)]\n";
    let to_unix: &str = leak(format!("{empty}{unix}{RS}"));
    let cases = vec![
        (
            "path-other",
            path.clone(),
            vec![
                ("src/a.rs", through),
                ("src/b.rs", to),
                ("src/lib.rs", q("windows")),
            ],
            None,
        ),
        (
            "lib-changed",
            named(""),
            and(("src/lib.rs", lib("#[cfg(windows)]\n"))),
            None,
        ),
        (
            "lib-equal",
            named(unix),
            vec![("src/a.rs", pass), ("src/b.rs", to_unix)],
            Some(true),
        ),
        (
            "path-same",
            path,
            vec![("src/a.rs", through), ("src/b.rs", to)],
            None,
        ),
        (
            "mod-rs",
            with(&[
                ("src/core.rs", "pub mod a;\npub mod b;\npub mod u;\n"),
                ("src/a.rs", ""),
                ("src/a/mod.rs", RS),
            ])
            .into_iter()
            .filter(|f| f.0 != "src/a.rs")
            .collect(),
            vec![("src/a/mod.rs", pass), ("src/b.rs", to)],
            Some(true),
        ),
        (
            "beside",
            with(&[("src/core.rs", core_x), ("src/x.rs", beside)]),
            moved.clone(),
            Some(true),
        ),
        (
            "beside-changed",
            with(&[("src/core.rs", core_x), ("src/x.rs", beside)]),
            and(("src/core.rs", core_x_windows)),
            None,
        ),
        ("crates", crates(windows), far, Some(true)),
        ("crates-changed", crates(mods), far_windows, None),
        (
            "program",
            with(&[
                ("Cargo.toml", two),
                ("src/prog.rs", "mod a;\nmod b;\nmod u;\nfn main() {}\n"),
            ]),
            moved.clone(),
            Some(true),
        ),
        (
            "program-other",
            with(&[
                ("Cargo.toml", two),
                (
                    "src/prog.rs",
                    "mod a;\n#[cfg(windows)]\nmod b;\nmod u;\nfn main() {}\n",
                ),
            ]),
            moved.clone(),
            None,
        ),
        (
            "no-manifest",
            with(&[("Cargo.toml", package("# path = \"src/core.rs\"\n"))]),
            moved,
            None,
        ),
    ];
    let mut bad = Vec::new();
    for (label, base, head, keeps) in cases {
        let (code, lost, _) = blast(&format!("proven-{label}"), &base, &head);
        let row = &lost["moved"]["symbols"][0];
        let right = row["name"] == "run" && row["oldPathKeepsIt"].as_bool() == keeps;
        if !right || (code == 0) != keeps.is_some() {
            bad.push(format!("CASE {label}: exit {code}: {row}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Two names asked through a circle of three files, from every file of it and in both orders: the one behind the
/// circle is still given, the other is gone, whatever was asked before.
#[test]
fn a_cut_search_says_nothing_of_the_next_name() {
    let mut bad = Vec::new();
    for names in [["given", "gone"], ["gone", "given"]] {
        let base = names
            .map(|n| format!("export {{ {n} }} from \"./{n}\";\n"))
            .concat();
        for (one, two) in [
            ("p", "q"),
            ("q", "p"),
            ("p", "r"),
            ("r", "p"),
            ("q", "r"),
            ("r", "q"),
        ] {
            let label = format!("{}-{one}{two}", names[0]);
            let star = |f: &str| format!("export * from \"./{f}\";\n");
            let (code, lost, _) = blast(
                &format!("ring-{label}"),
                &[
                    ("src/given.ts", "export const given = 1;\n"),
                    ("src/gone.ts", "export const gone = 1;\n"),
                    (
                        "src/p.ts",
                        "export * from \"./q\";\nexport * from \"./given\";\n",
                    ),
                    ("src/q.ts", "export * from \"./r\";\n"),
                    ("src/r.ts", "export * from \"./p\";\n"),
                    ("src/one.ts", &base),
                    ("src/two.ts", &base),
                ],
                &[("src/one.ts", &star(one)), ("src/two.ts", &star(two))],
            );
            let mut rows = Vec::new();
            for g in GROUPS {
                for r in lost[*g].as_array().into_iter().flatten() {
                    let file = r["at"].as_str().unwrap().split(':').next().unwrap();
                    rows.push(format!("{g} {} {file}", r["name"].as_str().unwrap_or("?")));
                }
            }
            rows.sort();
            if code != 1 || rows != ["reexports gone src/one.ts", "reexports gone src/two.ts"] {
                bad.push(format!("CASE {label}: exit {code}: {rows:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// A symbol that a sure and an unsure "*" both bring is not known to be given, whichever stands first or is longer.
#[test]
fn a_way_that_may_not_hold_counts_in_any_order() {
    let lib = "pub mod front;\npub mod s;\npub mod w;\npub mod x;\npub mod y;\n";
    let (named, far) = ("pub use crate::s::run;\n", "pub use crate::w::*;\n");
    let (sure, unsure) = (
        "pub use crate::x::*;\n",
        "#[cfg(unix)]\npub use crate::y::*;\n",
    );
    let same = "#[cfg(unix)]\npub use crate::x::*;\n";
    let both = "pub use crate::y::*;\n";
    let mut cases: Vec<Case> = Vec::new();
    for (label, x, y, one, two, known) in [
        ("near", named, named, sure, unsure, false),
        ("sure-far", far, named, sure, unsure, false),
        ("unsure-far", named, far, sure, unsure, false),
        ("one-file", named, named, sure, same, false),
        ("both-sure", named, named, sure, both, true),
    ] {
        for (order, head) in [("ab", [one, two]), ("ba", [two, one])] {
            cases.push((
                leak(format!("{label}-{order}")),
                vec![
                    ("src/lib.rs", lib),
                    ("src/s.rs", RS),
                    ("src/w.rs", named),
                    ("src/x.rs", x),
                    ("src/y.rs", y),
                    ("src/front.rs", named),
                ],
                vec![("src/front.rs", leak(head.concat()))],
                if known {
                    Want(0, "none", &[])
                } else {
                    Want(1, "unknown", &["src/front.rs:run"])
                },
            ));
        }
    }
    run("ways", &cases);
}

/// Python files that all name each other: a small circle is answered, a large one is not known and never safe.
#[test]
fn a_circle_of_python_files_ends() {
    let mut bad = Vec::new();
    for (n, kind, want) in [
        (2, "gone", 1),
        (3, "gone", 1),
        (4, "gone", 1),
        (2, "given", 0),
        (3, "given", 0),
        (4, "given", 0),
        (12, "gone", 1),
        (40, "gone", 1),
        (40, "given", 1),
    ] {
        let mut files = vec![
            ("app/__init__.py".to_string(), String::new()),
            (
                "app/z.py".to_string(),
                "def zed():\n    return 1\n".to_string(),
            ),
        ];
        for i in 0..n {
            let mut text = String::new();
            if kind == "given" && i == n - 1 {
                text.push_str("from .z import zed\n");
            }
            for j in (0..n).filter(|j| *j != i) {
                text.push_str(&format!("from .m{j} import *\n"));
            }
            text.push_str(&format!("def v{i}():\n    return 1\n"));
            files.push((format!("app/m{i}.py"), text));
        }
        let star = "from ..m0 import *\n";
        files.push((
            "app/one/__init__.py".into(),
            format!("{star}from ..z import zed\n"),
        ));
        let label = format!("py{n}-{kind}");
        let got = finishes(
            &format!("clique-{label}"),
            &files,
            &[("app/one/__init__.py", star)],
        );
        if got != Some(want) {
            bad.push(format!("CASE {label}: {got:?}, not {want}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Every moved symbol must be told as given by the old place or not: types and their fields by types, the others by
/// values. Returns what is wrong.
fn told_apart(
    label: &str,
    base: Files,
    head: Files,
    code: i32,
    types: bool,
    values: bool,
) -> Option<String> {
    let (got, _, data) = blast(label, base, head);
    let mut why = Vec::new();
    if got != code {
        why.push(format!("exit {got}, not {code}"));
    }
    let mut moved = 0;
    for s in data["symbols"].as_array().unwrap() {
        let reasons = s["reasons"].to_string();
        if !reasons.contains("moved from") {
            continue;
        }
        moved += 1;
        let kind = s["kind"].as_str().unwrap();
        let want = if matches!(kind, "interface" | "type" | "field") {
            types
        } else {
            values
        };
        if want == reasons.contains("does not re-export it")
            || want != reasons.contains("src/m.ts re-exports it")
        {
            why.push(format!("{kind} {}: {reasons}", s["target"]));
        }
    }
    if moved == 0 {
        why.push("nothing moved".into());
    }
    (!why.is_empty()).then(|| {
        format!(
            "CASE {}: {}",
            label.split_once('-').unwrap().1,
            why.join("; ")
        )
    })
}

const Q_TYPE: &str = "export interface Q {\n  a: number;\n}\n";
const Q_CONST: &str = "export const Q = { a: 1 };\n";

/// A type and a value of one name are two symbols, in whatever order they stand: a type-only re-export gives one.
#[test]
fn a_type_and_a_value_that_move_are_told_apart() {
    let alias = "export type Q = { a: number };\n";
    let function = "export function Q(): number {\n  return 1;\n}\n";
    let class = "export class Q {\n  b(): number {\n    return 1;\n  }\n}\n";
    let of_const = "import { Q } from \"./m\";\nexport const n = Q.a;\n";
    let of_function = "import { Q } from \"./m\";\nexport const n = Q();\n";
    let of_class = "import { Q } from \"./m\";\nexport const n = new Q().b();\n";
    let list = "export type { Q } from \"./n\";\n";
    let mut bad = Vec::new();
    for (label, ty, value, user, head, code, values) in [
        ("list", Q_TYPE, Q_CONST, of_const, list, 2, false),
        (
            "item",
            Q_TYPE,
            Q_CONST,
            of_const,
            "export { type Q } from \"./n\";\n",
            2,
            false,
        ),
        (
            "import",
            Q_TYPE,
            Q_CONST,
            of_const,
            "import type { Q } from \"./n\";\nexport { Q };\n",
            2,
            false,
        ),
        ("alias", alias, Q_CONST, of_const, list, 2, false),
        ("function", alias, function, of_function, list, 2, false),
        ("class", Q_TYPE, class, of_class, list, 2, false),
        ("unused", Q_TYPE, Q_CONST, K, list, 1, false),
        (
            "both",
            Q_TYPE,
            Q_CONST,
            of_const,
            "export { Q } from \"./n\";\n",
            0,
            true,
        ),
        (
            "both-class",
            Q_TYPE,
            class,
            of_class,
            "export { Q } from \"./n\";\n",
            0,
            true,
        ),
    ] {
        for (order, text) in [
            ("tv", format!("{ty}{value}")),
            ("vt", format!("{value}{ty}")),
        ] {
            bad.extend(told_apart(
                &format!("pair-{label}-{order}"),
                &[("src/m.ts", &text), ("src/u.ts", user)],
                &[("src/m.ts", head), ("src/n.ts", &text)],
                code,
                true,
                values,
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// "type" anywhere on the way holds for the whole way, and a way of names that ends nowhere ends the search.
#[test]
fn a_type_only_file_on_the_way_gives_no_value() {
    let both = format!("{Q_TYPE}{Q_CONST}");
    let turned = format!("{Q_CONST}{Q_TYPE}");
    let user = "import { Q } from \"./m\";\nexport const n = Q.a;\n";
    let front = "export { Q } from \"./mid\";\n";
    let list = "export type { Q } from \"./n\";\n";
    let far = "export { Q } from \"./far\";\n";
    let mut bad = Vec::new();
    // label, m.ts at base (n.ts at head), m.ts at head, the files between, whether values pass
    type Way<'a> = (&'a str, &'a str, &'a str, Vec<(&'a str, &'a str)>, bool);
    let cases: Vec<Way> = vec![
        ("list", Q_CONST, front, vec![("src/mid.ts", list)], false),
        (
            "item",
            Q_CONST,
            front,
            vec![("src/mid.ts", "export { type Q } from \"./n\";\n")],
            false,
        ),
        (
            "import",
            Q_CONST,
            front,
            vec![(
                "src/mid.ts",
                "import type { Q } from \"./n\";\nexport { Q };\n",
            )],
            false,
        ),
        (
            "through-import",
            Q_CONST,
            "import { Q } from \"./mid\";\nexport { Q };\n",
            vec![("src/mid.ts", list)],
            false,
        ),
        (
            "renamed",
            Q_CONST,
            "export { R as Q } from \"./mid\";\n",
            vec![("src/mid.ts", "export type { Q as R } from \"./n\";\n")],
            false,
        ),
        (
            "two",
            Q_CONST,
            front,
            vec![("src/mid.ts", far), ("src/far.ts", list)],
            false,
        ),
        (
            "two-first",
            Q_CONST,
            front,
            vec![
                ("src/mid.ts", "export type { Q } from \"./far\";\n"),
                ("src/far.ts", "export { Q } from \"./n\";\n"),
            ],
            false,
        ),
        (
            "star-between",
            Q_CONST,
            front,
            vec![
                ("src/mid.ts", "export * from \"./far\";\n"),
                ("src/far.ts", list),
            ],
            false,
        ),
        (
            "star-first",
            Q_CONST,
            "export * from \"./mid\";\n",
            vec![("src/mid.ts", list)],
            false,
        ),
        ("pair-tv", &both, front, vec![("src/mid.ts", list)], false),
        ("pair-vt", &turned, front, vec![("src/mid.ts", list)], false),
        (
            "circle",
            Q_CONST,
            front,
            vec![
                ("src/mid.ts", far),
                ("src/far.ts", "export { Q } from \"./mid\";\n"),
            ],
            false,
        ),
        (
            "values",
            Q_CONST,
            front,
            vec![("src/mid.ts", "export { Q } from \"./n\";\n")],
            true,
        ),
        (
            "values-two",
            Q_CONST,
            front,
            vec![
                ("src/mid.ts", far),
                ("src/far.ts", "export { Q } from \"./n\";\n"),
            ],
            true,
        ),
        (
            "values-renamed",
            Q_CONST,
            "export { R as Q } from \"./mid\";\n",
            vec![("src/mid.ts", "export { Q as R } from \"./n\";\n")],
            true,
        ),
        (
            "values-star",
            Q_CONST,
            front,
            vec![("src/mid.ts", "export * from \"./n\";\n")],
            true,
        ),
        (
            "values-pair",
            &both,
            front,
            vec![("src/mid.ts", "export { Q } from \"./n\";\n")],
            true,
        ),
    ];
    for (label, text, m, more, values) in cases {
        let mut head = vec![("src/m.ts", m), ("src/n.ts", text)];
        head.extend(more);
        let label = format!("mid-{label}");
        let code = if values { 0 } else { 2 };
        bad.extend(told_apart(
            &label,
            &[("src/m.ts", text), ("src/u.ts", user)],
            &head,
            code,
            true,
            values,
        ));
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// The same for a barrel that names another file on the way to the same symbol.
#[test]
fn a_barrel_that_turns_to_types_loses_the_value() {
    let a = ("src/a.ts", Q_CONST);
    let front = "export { Q } from \"./a\";\n";
    let lost = || Want(1, "reexports", &["src/index.ts", "\"Q\""]);
    let case = |label, base, head, want| -> Case<'static> { (label, base, head, want) };
    run(
        "turned",
        &[
            case(
                "list",
                vec![a, ("src/index.ts", front)],
                vec![
                    ("src/mid.ts", "export type { Q } from \"./a\";\n"),
                    ("src/index.ts", "export { Q } from \"./mid\";\n"),
                ],
                lost(),
            ),
            case(
                "renamed",
                vec![a, ("src/index.ts", front)],
                vec![
                    ("src/mid.ts", "export type { Q as R } from \"./a\";\n"),
                    ("src/index.ts", "export { R as Q } from \"./mid\";\n"),
                ],
                lost(),
            ),
            case(
                "values",
                vec![a, ("src/index.ts", front)],
                vec![
                    ("src/mid.ts", "export { Q } from \"./a\";\n"),
                    ("src/index.ts", "export { Q } from \"./mid\";\n"),
                ],
                Want(0, "none", &[]),
            ),
            case(
                "types",
                vec![a, ("src/index.ts", "export type { Q } from \"./a\";\n")],
                vec![
                    ("src/mid.ts", "export type { Q } from \"./a\";\n"),
                    ("src/index.ts", "export type { Q } from \"./mid\";\n"),
                ],
                Want(0, "none", &[]),
            ),
        ],
    );
}

/// A condition in a file on the way is never taken for a sure way.
#[test]
fn a_condition_on_the_way_is_never_safe() {
    let py = "from .a import run\n\n\ndef go():\n    return run(1)\n";
    let rs = "use crate::a::run;\npub fn go() -> i32 {\n    run(1)\n}\n";
    let mut bad = Vec::new();
    for (label, base, head) in [
        (
            "rust",
            vec![
                ("src/lib.rs", "pub mod a;\npub mod u;\n"),
                ("src/a.rs", RS),
                ("src/u.rs", rs),
            ],
            vec![
                (
                    "src/lib.rs",
                    "pub mod a;\npub mod b;\npub mod mid;\npub mod u;\n",
                ),
                ("src/b.rs", RS),
                ("src/mid.rs", "#[cfg(unix)]\npub use crate::b::run;\n"),
                ("src/a.rs", "pub use crate::mid::run;\n"),
            ],
        ),
        (
            "python",
            vec![("app/__init__.py", ""), ("app/a.py", PY), ("app/u.py", py)],
            vec![
                ("app/b.py", PY),
                (
                    "app/mid.py",
                    "import os\nif os.environ.get(\"X\"):\n    from .b import run\n",
                ),
                ("app/a.py", "from .mid import run\n"),
            ],
        ),
    ] {
        let (code, lost, _) = blast(&format!("onway-{label}"), &base, &head);
        if code != 2 {
            bad.push(format!("CASE {label}: exit {code}: {lost}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// An alias of a symbol that has a row itself gets none; when only the alias goes, it is named.
#[test]
fn an_alias_of_a_lost_symbol_gets_no_second_row() {
    let hidden = "namespace N {\n  export const v = 1;\n}\n";
    let open = "export namespace N {\n  export const v = 1;\n}\n";
    let (one, two) = ("export import V = N.v;\n", "export import W = N.v;\n");
    let user = "import { V } from \"./a\";\nexport const n = V;\n";
    let mut bad = Vec::new();
    for (label, space, before, after, code, own, second) in [
        ("hidden", hidden, one.to_string(), "", 2, 1, 0),
        ("open", open, one.to_string(), "", 2, 1, 0),
        ("target-stays", hidden, format!("{one}{two}"), two, 1, 0, 1),
        (
            "other-of-the-name",
            "namespace N {\n  export const v = 1;\n}\nnamespace M {\n  export const v = 2;\n}\n",
            format!("{one}export import A = M.v;\nexport import Z = M.v;\n"),
            "export import Z = M.v;\n",
            2,
            1,
            1,
        ),
    ] {
        let w = "export const w = 1;\n";
        let (base, head) = (format!("{space}{before}{w}"), format!("{space}{after}{w}"));
        let (got, lost, _) = blast(
            &format!("alias-{label}"),
            &[("src/a.ts", &base), ("src/u.ts", user)],
            &[("src/a.ts", &head)],
        );
        let count = |g: &str| lost[g].as_array().unwrap().len();
        if (got, count("exportedSymbols"), count("unknown")) != (code, own, second) {
            bad.push(format!("CASE {label}: exit {got}, not {code}: {lost}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Where the way ends, a name given as a type only is no value either.
#[test]
fn a_name_given_as_a_type_only_is_no_value() {
    let split = "interface Q {\n  a: number;\n}\nconst Q = { a: 1 };\nexport { Q as A };\nexport type { Q as B };\n";
    let mut bad = Vec::new();
    for (label, head, want) in [
        ("type", "export { B as Q } from \"./a\";\n", 1),
        ("value", "export { A as Q } from \"./a\";\n// n\n", 0),
    ] {
        let (code, lost, _) = blast(
            &format!("ends-{label}"),
            &[
                ("src/a.ts", split),
                ("src/index.ts", "export { A as Q } from \"./a\";\n"),
            ],
            &[("src/index.ts", head)],
        );
        if code != want {
            bad.push(format!("CASE {label}: exit {code}, not {want}: {lost}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Rust: a name passed on through another file is not followed, and that is said; it is not said to be gone.
#[test]
fn a_rust_name_through_another_file_is_not_known() {
    let user = "use crate::a::run;\npub fn go() -> i32 {\n    run(1)\n}\n";
    let mid = "pub use crate::mid::run;\n";
    let pass = "pub use crate::b::run;\n";
    let cfg = "#[cfg(unix)]\npub use crate::b::run;\n";
    let open = "whether src/a.rs re-exports it is not known";
    let mut bad = Vec::new();
    for (label, used, a, m, code, words) in [
        ("harmless", true, mid, pass, 2, open),
        ("cfg", true, mid, cfg, 2, open),
        ("unused", false, mid, pass, 1, open),
        ("direct", true, pass, pass, 0, "; src/a.rs re-exports it"),
        (
            "gone",
            true,
            "pub const A: i32 = 1;\n",
            pass,
            2,
            "src/a.rs does not re-export it",
        ),
    ] {
        let (got, _, data) = blast(
            &format!("through-{label}"),
            &[
                ("src/lib.rs", "pub mod a;\npub mod u;\n"),
                ("src/a.rs", RS),
                (
                    "src/u.rs",
                    if used {
                        user
                    } else {
                        "pub const U: i32 = 1;\n"
                    },
                ),
            ],
            &[
                (
                    "src/lib.rs",
                    "pub mod a;\npub mod b;\npub mod mid;\npub mod u;\n",
                ),
                ("src/b.rs", RS),
                ("src/mid.rs", m),
                ("src/a.rs", a),
            ],
        );
        let rows = data["symbols"].as_array().unwrap();
        let row = rows.iter().find(|s| s["target"] == "src/b.rs:run");
        let reasons = row.map(|r| r["reasons"].to_string()).unwrap_or_default();
        if got != code || !reasons.contains(words) {
            bad.push(format!("CASE {label}: exit {got}, not {code}: {reasons}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// What TypeScript 5.9.3 writes with --module commonjs for one file and its edits.
const EMITTED: &[(&str, &str)] = &[
    (
        "base",
        r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.v = exports.zapit = void 0;
exports.b2 = b2;
const zapit = () => 1;
exports.zapit = zapit;
function b2() { return 2; }
exports.v = 1;
"#,
    ),
    (
        "added",
        r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.extra = exports.v = exports.zapit = void 0;
exports.b2 = b2;
exports.more = more;
const zapit = () => 1;
exports.zapit = zapit;
function b2() { return 2; }
exports.v = 1;
exports.extra = 5;
function more() { return 6; }
"#,
    ),
    (
        "value",
        r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.v = exports.zapit = void 0;
exports.b2 = b2;
const zapit = () => 1;
exports.zapit = zapit;
function b2() { return 2; }
exports.v = 2;
"#,
    ),
    (
        "const_gone",
        r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.v = void 0;
exports.b2 = b2;
function b2() { return 2; }
exports.v = 1;
"#,
    ),
    (
        "function_gone",
        r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.v = exports.zapit = void 0;
const zapit = () => 1;
exports.zapit = zapit;
exports.v = 1;
"#,
    ),
    (
        "to_function",
        r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.v = void 0;
exports.zapit = zapit;
exports.b2 = b2;
function zapit() { return 1; }
function b2() { return 2; }
exports.v = 1;
"#,
    ),
    (
        "to_const",
        r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.v = exports.b2 = exports.zapit = void 0;
const zapit = () => 1;
exports.zapit = zapit;
const b2 = () => 2;
exports.b2 = b2;
exports.v = 1;
"#,
    ),
];

/// The same with --module umd: the compiler puts the text into this wrapper and indents it.
fn umd(body: &str) -> String {
    let body: String = body.lines().map(|l| format!("    {l}\n")).collect();
    format!(
        "(function (factory) {{\n    if (typeof module === \"object\" && typeof module.exports === \"object\") {{\n        var v = factory(require, exports);\n        if (v !== undefined) module.exports = v;\n    }}\n    else if (typeof define === \"function\" && define.amd) {{\n        define([\"require\", \"exports\"], factory);\n    }}\n}})(function (require, exports) {{\n{body}}});\n"
    )
}

fn under_if(body: &str) -> String {
    format!("if (globalThis.cjs) {{\n{body}}}\n")
}

/// exports.x under a condition is compared by its name and the places that give it a value, not by its text.
#[test]
fn a_conditional_export_is_compared_by_name() {
    let text = |v: &str| EMITTED.iter().find(|e| e.0 == v).unwrap().1;
    let base = text("base");
    let void = base.replace("exports.zapit = zapit;\n", "");
    type Wrap = fn(&str) -> String;
    let forms: [(&str, Wrap); 3] = [("umd", umd), ("if", under_if), ("plain", |t| t.to_string())];
    let mut cases: Vec<Case> = Vec::new();
    for (form, wrap) in forms {
        for (edit, head, gone) in [
            ("added", text("added"), ""),
            ("value", text("value"), ""),
            ("const-gone", text("const_gone"), "zapit"),
            ("function-gone", text("function_gone"), "b2"),
            ("to-function", text("to_function"), ""),
            ("to-const", text("to_const"), ""),
            ("void-stays", void.as_str(), "zapit"),
        ] {
            let want = if gone.is_empty() {
                Want(0, "none", &[])
            } else if form == "plain" {
                Want(
                    1,
                    "exportedSymbols",
                    if gone == "b2" {
                        &["src/m.js", "b2"]
                    } else {
                        &["src/m.js", "zapit"]
                    },
                )
            } else {
                Want(
                    1,
                    "unknown",
                    if gone == "b2" {
                        &["src/m.js", "not known", "b2"]
                    } else {
                        &["src/m.js", "not known", "zapit"]
                    },
                )
            };
            cases.push((
                leak(format!("{form}-{edit}")),
                vec![("src/m.js", leak(wrap(base)))],
                vec![("src/m.js", leak(wrap(head)))],
                want,
            ));
        }
    }
    run("cond", &cases);
}

/// Names that come under a condition or leave it, by hand: what is still set for certain is not lost.
#[test]
fn a_name_that_changes_its_condition_is_told_only_when_it_may_be_lost() {
    let f = "function f() {\n  return 1;\n}\nfunction g() {\n  return 2;\n}\n";
    let on = |body: &str| format!("if (globalThis.x) {{\n  {body}\n}}\n");
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let named: &[&str] = &["src/m.js", "not known", "zapit"];
    let (z, void) = ("exports.zapit = f;", "exports.zapit = void 0;");
    let both = "if (globalThis.x) {\n  exports.zapit = f;\n} else {\n  exports.zapit = g;\n}\n";
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        (
            "to-condition",
            format!("{z}\n"),
            on(z),
            Want(1, "unknown", named),
        ),
        ("to-always", on(z), format!("{z}\n"), Want(0, "none", &[])),
        (
            "to-always-void",
            on(z),
            format!("{void}\n"),
            Want(1, "unknown", named),
        ),
        (
            "one-branch",
            both.to_string(),
            on(z),
            Want(1, "unknown", named),
        ),
        (
            "trap",
            format!("{void}\n{}", on(z)),
            format!("{void}\n"),
            Want(1, "unknown", named),
        ),
        (
            "trap-constant",
            format!("{void}\n{}", on("exports.zapit = 1;")),
            format!("{void}\n{}", on("exports.zapit = 2;")),
            Want(0, "none", &[]),
        ),
        (
            "trap-value",
            format!("{void}\n{}", on(z)),
            format!("{void}\n{}", on("exports.zapit = g;")),
            Want(1, "exportedSymbols", &["src/m.js:f"]),
        ),
        (
            "only-void-gone",
            on("exports.zapit = void 0; exports.b2 = 1;"),
            on("exports.b2 = 1;"),
            Want(1, "unknown", named),
        ),
        (
            "undefined",
            on(z),
            on("exports.zapit = undefined;"),
            Want(1, "unknown", named),
        ),
        (
            "chain",
            on("exports.a = exports.zapit = f;"),
            on("exports.a = exports.zapit = void 0; exports.a = f;"),
            Want(1, "unknown", named),
        ),
        (
            "chain-same",
            on("exports.a = exports.zapit = f;"),
            on("exports.a = f; exports.zapit = g;"),
            Want(0, "none", &[]),
        ),
        (
            "computed-beside",
            on("exports[globalThis.k] = 1; exports.zapit = 1;"),
            on("exports[globalThis.k] = 1; exports.zapit = 2;"),
            Want(0, "none", &[]),
        ),
        (
            "computed",
            on("exports[globalThis.k] = 1; exports.zapit = 1;"),
            on("exports[globalThis.l] = 1; exports.zapit = 1;"),
            Want(1, "unknown", &["src/m.js", "not known"]),
        ),
        (
            "deleted",
            on(z),
            format!("{}delete exports.zapit;\n", on(z)),
            Want(1, "unknown", &["src/m.js", "not known"]),
        ),
        (
            "body",
            on("exports.zapit = function () { return 1; };"),
            on("exports.zapit = function () { return 2; };"),
            Want(0, "none", &[]),
        ),
    ] {
        cases.push((label, vec![m(&base)], vec![m(&head)], want));
    }
    // who uses the symbol: a certain loss is not hidden by a change beside it, an uncertain one is not certain
    let user = (
        "src/u.js",
        "import { f } from \"./m\";\nexport const n = f();\n",
    );
    let e = "exports.f = f;";
    let v = |n: i32| on(&format!("exports.v = {n};"));
    for (label, base, head, want) in [
        (
            "user-gone",
            format!("{e}\n{}", v(1)),
            v(2),
            Want(2, "exportedSymbols", &["src/m.js:f"]),
        ),
        (
            "user-to-condition",
            format!("{e}\n"),
            on(e),
            Want(1, "unknown", &["src/m.js", "not known"]),
        ),
        (
            "user-condition-gone",
            on(e),
            String::new(),
            Want(1, "unknown", &["src/m.js", "not known"]),
        ),
        (
            "user-to-always",
            on(e),
            format!("{e}\n"),
            Want(0, "none", &[]),
        ),
    ] {
        cases.push((label, vec![m(&base), user], vec![m(&head)], want));
    }
    // a barrel: what a file gives under a condition may or may not be there
    let k = ("src/k.ts", "export const zapit = 1;\n");
    let front = "export { zapit } from \"./k\";\n";
    cases.push((
        "barrel",
        vec![k, m(&on(z)), ("src/index.ts", front)],
        vec![("src/index.ts", "export * from \"./m.js\";\n")],
        Want(1, "unknown", &["src/index.ts", "not known"]),
    ));
    quiet_when_marked(
        &mut cases,
        &[
            "to-always",
            "user-to-always",
            "trap-constant",
            "chain-same",
            "computed-beside",
        ],
    );
    run("turn", &cases);
}

/// A type that takes the name of a value does not give the value.
#[test]
fn a_type_in_the_place_of_a_value_is_no_value() {
    let o = (
        "src/o.ts",
        "export const v = 1;\nexport type T = number;\nexport interface I {\n  a: number;\n}\n",
    );
    let mid = ("src/mid.ts", "export { T as zapit } from \"./o\";\n");
    let w = "export const w = 1;\n";
    let table = "const box = { zapit: 1, e: 2 };\n";
    let named: &[&str] = &["src/a.ts", "not known", "zapit"];
    let mut cases: Vec<Case> = Vec::new();
    for (form, base, rest, user) in [
        (
            "import",
            format!("export import zapit = require(\"./o\");\n{w}"),
            w.to_string(),
            "import { zapit } from \"./a\";\nexport const n = zapit.v;\n",
        ),
        (
            "parts",
            format!("{table}export const {{ zapit, e }} = box;\n"),
            format!("{table}export const {{ e }} = box;\n"),
            "import { zapit } from \"./a\";\nexport const n = zapit + 1;\n",
        ),
    ] {
        for (label, add, value) in [
            ("type", "export type zapit = number;\n", false),
            (
                "interface",
                "export interface zapit {\n  a: number;\n}\n",
                false,
            ),
            (
                "type-list",
                "type zapit = number;\nexport type { zapit };\n",
                false,
            ),
            (
                "class-as-type",
                "class C {}\nexport type { C as zapit };\n",
                false,
            ),
            (
                "reexport-type",
                "export { T as zapit } from \"./o\";\n",
                false,
            ),
            (
                "reexport-type-only",
                "export type { v as zapit } from \"./o\";\n",
                false,
            ),
            ("reexport-far", "export { zapit } from \"./mid\";\n", false),
            ("nothing", "", false),
            ("const", "export const zapit = 1;\n", true),
            (
                "function",
                "export function zapit(): number {\n  return 1;\n}\n",
                true,
            ),
            ("class", "export class zapit {}\n", true),
            ("enum", "export enum zapit {\n  A,\n}\n", true),
            (
                "reexport-value",
                "export { v as zapit } from \"./o\";\n",
                true,
            ),
            (
                "both",
                "export type zapit = number;\nexport const zapit = 1;\n",
                true,
            ),
        ] {
            cases.push((
                leak(format!("{form}-{label}")),
                vec![o, mid, ("src/a.ts", leak(base.clone())), ("src/u.ts", user)],
                vec![("src/a.ts", leak(format!("{rest}{add}")))],
                if value {
                    Want(0, "none", &[])
                } else {
                    Want(1, "unknown", named)
                },
            ));
        }
    }
    cases.push((
        "type-at-base",
        vec![
            o,
            (
                "src/a.ts",
                leak(format!("export import type zapit = require(\"./o\");\n{w}")),
            ),
        ],
        vec![(
            "src/a.ts",
            leak(format!("export type zapit = number;\n{w}")),
        )],
        Want(0, "none", &[]),
    ));
    run("still", &cases);
}

/// Where the text shows a name and no symbol of it, the index knows one of a type and a value: the other is not known.
#[test]
fn the_other_symbol_behind_an_alias_is_not_known() {
    let mid = "import * as N from \"./n\";\nexport import Q = N.Q;\n";
    let mut bad = Vec::new();
    for (order, text) in [
        ("tv", format!("{Q_TYPE}{Q_CONST}")),
        ("vt", format!("{Q_CONST}{Q_TYPE}")),
    ] {
        for (label, user, code) in [
            (
                "member",
                "import type { Q } from \"./m\";\nexport const n = (x: Q) => x.a;\n",
                2,
            ),
            (
                "list",
                "import type { Q } from \"./m\";\nexport const n: Q[] = [];\n",
                1,
            ),
            (
                "value",
                "import { Q } from \"./m\";\nexport const n = Q.a;\n",
                1,
            ),
        ] {
            let (got, _, data) = blast(
                &format!("tied-{label}-{order}"),
                &[("src/m.ts", &text), ("src/u.ts", user)],
                &[
                    ("src/n.ts", &text),
                    ("src/mid.ts", mid),
                    ("src/m.ts", "export { Q } from \"./mid\";\n"),
                ],
            );
            let said = |kind: &str| {
                let rows = data["symbols"].as_array().unwrap().iter();
                rows.filter(|s| s["kind"] == kind)
                    .map(|s| s["reasons"].to_string())
                    .collect::<String>()
            };
            let open = "whether src/m.ts re-exports it is not known";
            if got != code
                || !said("interface").contains(open)
                || !said("variable").contains("; src/m.ts re-exports it")
            {
                bad.push(format!(
                    "CASE {label}-{order}: exit {got}, not {code}: {} {}",
                    said("interface"),
                    said("variable")
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// The files of a small Rust crate; more: what replaces or joins them.
fn crate_of(more: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let mut out = vec![
        (
            "src/lib.rs",
            "pub mod a;\npub mod mid;\npub mod u;\npub mod x;\npub mod y;\npub mod z;\n",
        ),
        (
            "src/u.rs",
            "use crate::a::run;\npub fn go() -> i32 {\n    run(1)\n}\n",
        ),
        ("src/mid.rs", "pub const M: i32 = 1;\n"),
        ("src/x.rs", "pub fn x1() -> i32 {\n    1\n}\n"),
        ("src/y.rs", "pub fn y1() -> i32 {\n    1\n}\n"),
        ("src/z.rs", "pub fn z1() -> i32 {\n    1\n}\n"),
    ];
    out.retain(|(f, _)| more.iter().all(|m| m.0 != *f));
    out.extend(more);
    out
}

/// A star that goes from a use list is told with the module its own path names.
#[test]
fn a_star_of_a_use_list_is_told_with_its_own_module() {
    let with = |home: &str| leak(format!("pub fn {home}1() -> i32 {{\n    1\n}}\n{RS}"));
    let mut cases: Vec<Case> = Vec::new();
    for (label, home, before, after, told) in [
        ("gone", "y", "{x::*, y::*}", "{x::*}", "src/y.rs"),
        ("gone-turned", "y", "{y::*, x::*}", "{x::*}", "src/y.rs"),
        ("replaced", "y", "{x::*, y::*}", "{x::*, z::*}", "src/y.rs"),
        ("mirror", "x", "{x::*, y::*}", "{y::*}", "src/x.rs"),
        (
            "lines",
            "y",
            "{\n    x::*,\n    y::*,\n}",
            "{\n    x::*,\n}",
            "src/y.rs",
        ),
        ("beside-name", "y", "{x::x1, y::*}", "{x::x1}", "src/y.rs"),
        ("order", "y", "{x::*, y::*}", "{y::*, x::*}", ""),
        (
            "split",
            "y",
            "{x::*, y::*}",
            "x::*;\npub use crate::y::*",
            "",
        ),
    ] {
        let file = if home == "y" { "src/y.rs" } else { "src/x.rs" };
        let a = |l: &str| ("src/a.rs", leak(format!("pub use crate::{l};\n")));
        cases.push((
            label,
            crate_of(&[(file, with(home)), a(before)]),
            vec![a(after)],
            match told {
                "" => Want(0, "none", &[]),
                "src/x.rs" => Want(1, "unknown", &["src/a.rs", "src/x.rs", "not known"]),
                _ => Want(1, "unknown", &["src/a.rs", "src/y.rs", "not known"]),
            },
        ));
    }
    run("list", &cases);
}

/// A moved item is looked for in the module that each name and star of a use list names itself.
#[test]
fn a_use_list_leads_each_name_to_its_own_module() {
    let gives = "; src/a.rs re-exports it";
    let not = "src/a.rs does not re-export it";
    let open = "whether src/a.rs re-exports it is not known";
    let pass = ("src/mid.rs", "pub use crate::y::run;\n");
    let middle = [pass];
    // the index lists the modules of a line by name: here the other one comes first
    let early = [
        pass,
        (
            "src/lib.rs",
            "pub mod a;\npub mod c;\npub mod mid;\npub mod u;\npub mod x;\npub mod y;\npub mod z;\n",
        ),
        ("src/c.rs", "pub fn c1() -> i32 {\n    1\n}\n"),
    ];
    let nest = [
        ("src/x.rs", "pub mod p;\npub mod q;\n"),
        ("src/x/p.rs", "pub fn p1() -> i32 {\n    1\n}\n"),
        ("src/x/q.rs", "pub fn q1() -> i32 {\n    1\n}\n"),
    ];
    let own = [
        ("src/a/x.rs", "pub fn ax() -> i32 {\n    1\n}\n"),
        ("src/a/y.rs", "pub fn ay() -> i32 {\n    1\n}\n"),
    ];
    let kind = [("src/x.rs", "pub enum Kind {\n    One,\n    Two,\n}\n")];
    let mods = "pub mod x;\npub mod y;\n";
    type Move<'a> = (
        &'a str,
        &'a [(&'static str, &'static str)],
        &'a str,
        &'a str,
        &'a str,
        i32,
        &'a str,
    );
    // label, more files, the start of a.rs, its use at head, the new file, exit code, what is said
    let moves: Vec<Move> = vec![
        (
            "into-y",
            &[],
            "",
            "crate::{x::*, y::*}",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "into-y-turned",
            &[],
            "",
            "crate::{y::*, x::*}",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "into-x",
            &[],
            "",
            "crate::{x::*, y::*}",
            "src/x.rs",
            0,
            gives,
        ),
        ("into-z", &[], "", "crate::{x::*, y::*}", "src/z.rs", 2, not),
        (
            "star-of-another",
            &[],
            "",
            "crate::{z::*, x::x1}",
            "src/x.rs",
            2,
            not,
        ),
        (
            "star-and-name",
            &[],
            "",
            "crate::{x::x1, x::*, y::y1}",
            "src/x.rs",
            0,
            gives,
        ),
        (
            "lines",
            &[],
            "",
            "crate::{\n    x::*,\n    y::*,\n}",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "super",
            &[],
            "",
            "super::{x::*, y::*}",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "two-statements",
            &[],
            "",
            "crate::x::*; pub use crate::y::*",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "self-in-list",
            &[],
            "",
            "crate::x::{self, *}; pub use crate::y::{self, *}",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "nested",
            &nest,
            "",
            "crate::{x::{p::*, q::*}, z::z1}",
            "src/x/q.rs",
            0,
            gives,
        ),
        (
            "self",
            &own,
            mods,
            "self::{x::*, y::*}",
            "src/a/y.rs",
            0,
            gives,
        ),
        ("bare", &own, mods, "{x::*, y::*}", "src/a/y.rs", 0, gives),
        (
            "as",
            &[],
            "",
            "crate::{x::x1 as one, y::run as run}",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "as-other",
            &[],
            "",
            "crate::{x::x1 as run, y::run as two}",
            "src/y.rs",
            2,
            not,
        ),
        (
            "enum-beside",
            &kind,
            "",
            "crate::{x::Kind::*, y::*}",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "enum-apart",
            &kind,
            "",
            "crate::x::Kind::*;\npub use crate::y::*",
            "src/y.rs",
            0,
            gives,
        ),
        (
            "enum-alone",
            &kind,
            "",
            "crate::x::Kind::*",
            "src/x.rs",
            2,
            open,
        ),
        (
            "through",
            &middle,
            "",
            "crate::{x::x1, mid::run}",
            "src/y.rs",
            2,
            open,
        ),
        (
            "through-turned",
            &middle,
            "",
            "crate::{mid::run, x::x1}",
            "src/y.rs",
            2,
            open,
        ),
        (
            "through-lines",
            &middle,
            "",
            "crate::{\n    x::x1,\n    mid::run,\n}",
            "src/y.rs",
            2,
            open,
        ),
        (
            "through-early",
            &early,
            "",
            "crate::{c::c1, mid::run}",
            "src/y.rs",
            2,
            open,
        ),
        (
            "through-early-turned",
            &early,
            "",
            "crate::{mid::run, c::c1}",
            "src/y.rs",
            2,
            open,
        ),
    ];
    let mut bad = Vec::new();
    let mut check = |label: &str, base: Files, head: Files, code: i32, words: &str| {
        let (got, _, data) = blast(&format!("leads-{label}"), base, head);
        let rows = data["symbols"].as_array().unwrap().iter();
        let said: String = rows
            .filter(|s| s["kind"] == "function" && s["target"].as_str().unwrap().ends_with(":run"))
            .map(|s| s["reasons"].to_string())
            .collect();
        if got != code || !said.contains(words) {
            bad.push(format!("CASE {label}: exit {got}, not {code}: {said}"));
        }
    };
    for (label, more, top, list, to, code, words) in moves {
        let mut base = crate_of(more);
        // the middle file passes the name on only at head
        let (mid, plain): (Vec<_>, Vec<_>) = base.iter().copied().partition(|f| *f == pass);
        base = plain;
        let there = base.iter().find(|f| f.0 == to).unwrap().1;
        let a = format!("{top}{RS}");
        base.push(("src/a.rs", &a));
        if !mid.is_empty() {
            base.push(("src/mid.rs", "pub const M: i32 = 1;\n"));
        }
        let (moved, front) = (format!("{there}{RS}"), format!("{top}pub use {list};\n"));
        let mut head = mid;
        head.extend([(to, moved.as_str()), ("src/a.rs", front.as_str())]);
        check(label, &base, &head, code, words);
    }
    let inner = format!("pub fn x1() -> i32 {{\n    1\n}}\npub mod inner {{\n{RS}}}\n");
    let mut base = crate_of(&[]);
    base.push(("src/a.rs", RS));
    check(
        "inline-module",
        &base,
        &[
            ("src/x.rs", &inner),
            ("src/a.rs", "pub use crate::x::inner::*;\n"),
        ],
        0,
        gives,
    );
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Right and to stay so: a namespace that goes, a type-only file on the way that the change leaves
/// alone, a syntax error beside the way, a test module at the end of a Rust file.
#[test]
fn what_the_reading_found_right_stays_right() {
    let ns = "export namespace Lib {\n  export const k = 1;\n}\n";
    let user = "import { Q } from \"./m\";\nexport const n = Q.a;\n";
    let mut bad = Vec::new();
    let tail = format!("{RS}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}");
    let rust = crate_of(&[]);
    let mut moved = rust.clone();
    moved.push(("src/a.rs", &tail));
    let to_y = format!("pub fn y1() -> i32 {{\n    1\n}}\n{RS}");
    let front = format!("pub use crate::y::run;\n{}", &tail[RS.len()..]);
    let both = format!("{Q_TYPE}{Q_CONST}");
    type Tree<'a> = Vec<(&'a str, &'a str)>;
    let cases: Vec<(&str, Tree, Tree, i32)> = vec![
        (
            "namespace",
            vec![("src/a.ts", ns), ("src/k.ts", K)],
            vec![("src/a.ts", K)],
            1,
        ),
        (
            "unchanged-middle",
            vec![
                ("src/m.ts", Q_CONST),
                ("src/n.ts", Q_TYPE),
                ("src/mid.ts", "export type { Q } from \"./n\";\n"),
                ("src/u.ts", user),
            ],
            vec![
                ("src/m.ts", "export { Q } from \"./mid\";\n"),
                ("src/n.ts", &both),
            ],
            2,
        ),
        (
            "error-beside",
            vec![("src/m.ts", Q_CONST), ("src/mid.ts", K), ("src/u.ts", user)],
            vec![
                ("src/m.ts", "export { Q } from \"./mid\";\n"),
                ("src/n.ts", Q_CONST),
                (
                    "src/mid.ts",
                    "export const k = 1;\nexport { Q } from \"./n\";\nconst b = ;\n",
                ),
            ],
            0,
        ),
        (
            "test-module-last",
            moved,
            vec![("src/a.rs", &front), ("src/y.rs", &to_y)],
            0,
        ),
    ];
    for (label, base, head, code) in cases {
        let (got, lost, _) = blast(&format!("right-{label}"), &base, &head);
        if got != code {
            bad.push(format!("CASE {label}: exit {got}, not {code}: {lost}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// "exports.f = void 0" gives nothing: a name that had a value and is only set to that now is lost.
#[test]
fn a_name_set_only_to_undefined_is_not_given() {
    let f = "function f() {\n  return 1;\n}\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let user = (
        "src/u.js",
        "import { f } from \"./m\";\nexport const n = f();\n",
    );
    let both = "exports.f = void 0;\nexports.f = f;\n";
    let lost: &[&str] = &["src/m.js:f"];
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        (
            "stays",
            both,
            "exports.f = void 0;\n",
            Want(2, "exportedSymbols", lost),
        ),
        (
            "undefined",
            "exports.f = f;\n",
            "exports.f = undefined;\n",
            Want(2, "exportedSymbols", lost),
        ),
        (
            "chain",
            "exports.a = exports.f = f;\n",
            "exports.a = exports.f = void 0;\n",
            Want(2, "exportedSymbols", lost),
        ),
        (
            "literal",
            "module.exports = { f, k: 1 };\n",
            "module.exports = { f: undefined, k: 1 };\n",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "literal-void",
            "module.exports = { f, k: 1 };\n",
            "module.exports = { f: void 0, k: 1 };\n",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "literal-gone",
            "module.exports = { f, k: 1 };\n",
            "module.exports = { k: 1 };\n",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "after",
            "exports.f = f;\n",
            "exports.f = f;\nexports.f = void 0;\n",
            Want(2, "exportedSymbols", lost),
        ),
        (
            "between",
            "exports.f = f;\n",
            "exports.f = f;\nexports.f = void 0;\nexports.f = f;\n",
            Want(0, "none", &[]),
        ),
        (
            "chain-one",
            "exports.f = exports.g = f;\n",
            "exports.f = void 0;\nexports.g = f;\n",
            Want(2, "exportedSymbols", lost),
        ),
        (
            "to-function",
            both,
            "exports.f = f;\n",
            Want(0, "none", &[]),
        ),
        ("order", "exports.f = f;\n", both, Want(0, "none", &[])),
        (
            "unread",
            both,
            "exports.f = void 0;\nfill(exports);\n",
            Want(1, "unknown", &["src/m.js", "not known"]),
        ),
    ] {
        cases.push((label, vec![m(base), user], vec![m(head)], want));
    }
    for (label, base, head, want) in [
        (
            "stays-unused",
            both,
            "exports.f = void 0;\n",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "after-unused",
            "exports.f = f;\n",
            "exports.f = f;\nexports.f = void 0;\n",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "literal-unused",
            "module.exports = { f, k: 1 };\n",
            "module.exports = { f: undefined, k: 1 };\n",
            Want(1, "exportedSymbols", lost),
        ),
        (
            "condition-then-void",
            "if (globalThis.x) {\n  exports.f = f;\n}\n",
            "if (globalThis.x) {\n  exports.f = f;\n}\nexports.f = void 0;\n",
            Want(1, "unknown", &["src/m.js", "not known", "f"]),
        ),
        (
            "no-symbol",
            "exports.v = void 0;\nexports.v = 1;\n",
            "exports.v = void 0;\n",
            Want(1, "exportedSymbols", &["src/m.js:v"]),
        ),
        (
            "only-void-gone",
            "exports.q = void 0;\nexports.f = f;\n",
            "exports.f = f;\n",
            Want(0, "none", &[]),
        ),
        (
            "only-void-stays",
            "exports.q = void 0;\nexports.f = f;\n",
            "exports.q = void 0;\nexports.f = f;\n// n\n",
            Want(0, "none", &[]),
        ),
    ] {
        cases.push((label, vec![m(base)], vec![m(head)], want));
    }
    run("blank", &cases);
}

/// What stands in "mod name { }" of a file is no name of that file: the item loses its old path when it goes there.
#[test]
fn a_module_inside_a_file_is_a_place_of_its_own() {
    let inner: &str = leak(format!("pub mod inner {{\n{RS}}}\n"));
    let x1 = "pub fn x1() -> i32 {\n    1\n}\n";
    let user = "use crate::a::run;\npub fn go() -> i32 {\n    run(1)\n}\n";
    let user_inner = "use crate::a::inner::run;\npub fn go() -> i32 {\n    run(1)\n}\n";
    let none = "pub const U: i32 = 1;\n";
    let into = |more: &str| leak(format!("{x1}{more}{inner}"));
    let private = leak(into("pub use inner::*;\n").replace("pub mod inner", "mod inner"));
    let own = |more: &str| leak(format!("{more}{inner}"));
    let other = leak(inner.replace("inner", "other"));
    let edited = leak(inner.replace("a * 9", "a * 8"));
    let not = "src/a.rs does not re-export it";
    let lost = "no longer exported as run";
    let lost_inner = "no longer exported as inner::run";
    let kept = "; src/a.rs re-exports it";
    let with_k = leak(into("").replace("pub mod inner {\n", "pub mod inner {\npub fn k() {}\n"));
    let closed = leak(into("").replace("pub mod inner", "mod inner"));
    let at_x = leak(format!("{x1}{RS}"));
    let rest = "pub mod inner {\n    pub const I: i32 = 1;\n}\n";
    let top = |s: &str| leak(format!("{s}{rest}"));
    let through = "pub mod inner {\n    pub use crate::x::run;\n}\n";
    let through_star = "pub mod inner {\n    pub use crate::x::*;\n}\n";
    let open = "whether src/a.rs re-exports it is not known";
    let mut bad = Vec::new();
    // label, a.rs at base, a.rs and x.rs at head, the user, exit code, what is said of run
    for (label, a, a_now, x_now, u, code, words) in [
        ("star", RS, "pub use crate::x::*;\n", into(""), user, 2, not),
        (
            "other-name",
            RS,
            "pub use crate::x::x1;\n",
            into(""),
            user,
            2,
            not,
        ),
        (
            "star-of-module",
            RS,
            "pub use crate::x::inner::*;\n",
            into(""),
            user,
            0,
            "",
        ),
        (
            "star-in-between",
            RS,
            "pub use crate::x::*;\n",
            into("pub use inner::*;\n"),
            user,
            0,
            "",
        ),
        (
            "private-module",
            RS,
            "pub use crate::x::*;\n",
            private,
            user,
            0,
            "",
        ),
        (
            "name-in-between",
            RS,
            "pub use crate::x::*;\n",
            into("pub use self::inner::run;\n"),
            user,
            0,
            "",
        ),
        ("own-used", RS, own(""), x1, user, 2, lost),
        ("own-unused", RS, own(""), x1, none, 1, lost),
        (
            "own-passed",
            RS,
            own("pub use inner::run;\n"),
            x1,
            user,
            0,
            "",
        ),
        (
            "own-passed-self",
            RS,
            own("pub use self::inner::run;\n"),
            x1,
            user,
            0,
            "",
        ),
        (
            "own-passed-star",
            RS,
            own("pub use inner::*;\n"),
            x1,
            user,
            0,
            "",
        ),
        (
            "own-passed-cfg",
            RS,
            own("#[cfg(unix)]\npub use inner::run;\n"),
            x1,
            user,
            1,
            "",
        ),
        ("own-back", inner, RS, x1, user_inner, 1, lost_inner),
        ("own-renamed", inner, other, x1, user_inner, 1, lost_inner),
        (
            "out-name",
            inner,
            top("pub use crate::x::run;\n"),
            at_x,
            user_inner,
            1,
            not,
        ),
        (
            "out-star",
            inner,
            top("pub use crate::x::*;\n"),
            at_x,
            user_inner,
            1,
            not,
        ),
        (
            "out-name-module-gone",
            inner,
            "pub use crate::x::run;\n",
            at_x,
            user_inner,
            1,
            not,
        ),
        ("out-nothing", inner, rest, at_x, user_inner, 1, not),
        (
            "out-uncounted",
            inner,
            rest,
            at_x,
            user_inner,
            1,
            "are not counted",
        ),
        (
            "out-through-module",
            inner,
            through,
            at_x,
            user_inner,
            1,
            open,
        ),
        (
            "out-star-in-module",
            inner,
            through_star,
            at_x,
            user_inner,
            1,
            open,
        ),
        ("mirror", RS, through, at_x, user, 2, open),
        (
            "name-of-module",
            RS,
            "pub use crate::x::inner::run;\n",
            into(""),
            user,
            0,
            kept,
        ),
        (
            "name-in-list",
            RS,
            "pub use crate::x::inner::{run};\n",
            into(""),
            user,
            0,
            kept,
        ),
        (
            "name-beside",
            RS,
            "pub use crate::x::{inner::run, x1};\n",
            into(""),
            user,
            0,
            kept,
        ),
        (
            "name-beside-turned",
            RS,
            "pub use crate::x::{x1, inner::{run}};\n",
            into(""),
            user,
            0,
            kept,
        ),
        (
            "name-super",
            RS,
            "pub use super::x::inner::run;\n",
            into(""),
            user,
            0,
            kept,
        ),
        (
            "name-of-another",
            RS,
            "pub use crate::x::inner::k;\n",
            with_k,
            user,
            2,
            not,
        ),
        (
            "name-as-another",
            RS,
            "pub use crate::x::inner::k as run;\n",
            with_k,
            user,
            2,
            not,
        ),
        (
            "name-in-private",
            RS,
            "pub use crate::x::inner::run;\n",
            closed,
            user,
            2,
            open,
        ),
        (
            "star-of-private",
            RS,
            "pub use crate::x::inner::*;\n",
            closed,
            user,
            2,
            open,
        ),
        ("own-stays", inner, edited, x1, user_inner, 0, ""),
    ] {
        let (got, lost, data) = blast(
            &format!("nest-{label}"),
            &crate_of(&[("src/a.rs", a), ("src/x.rs", x1), ("src/u.rs", u)]),
            &[("src/a.rs", a_now), ("src/x.rs", x_now)],
        );
        let rows = data["symbols"].as_array().unwrap().iter();
        let said: String = rows
            .filter(|s| s["target"].as_str().unwrap().contains(":run"))
            .map(|s| s["reasons"].to_string())
            .collect();
        if got != code || !said.contains(words) {
            bad.push(format!(
                "CASE {label}: exit {got}, not {code}: {said} {lost}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// A star of a file with a module of its own: another star to that file gives the module, too, a single name does not.
#[test]
fn a_star_brings_the_modules_of_a_file() {
    let x: &str = leak(format!(
        "pub fn x1() -> i32 {{\n    1\n}}\npub mod inner {{\n{RS}}}\n"
    ));
    let base = || {
        crate_of(&[
            ("src/a.rs", "pub use crate::x::*;\n"),
            ("src/mid.rs", "pub use crate::x::*;\n"),
            ("src/x.rs", x),
            ("src/u.rs", "pub const U: i32 = 1;\n"),
        ])
    };
    run(
        "brings",
        &[
            (
                "far-star",
                base(),
                vec![("src/a.rs", "pub use crate::mid::*;\n")],
                Want(0, "none", &[]),
            ),
            (
                "module-gone",
                base(),
                vec![("src/a.rs", "pub use crate::x::x1;\n")],
                Want(1, "unknown", &["src/a.rs", "src/x.rs"]),
            ),
        ],
    );
}

/// A private "mod name { }" is open to the modules below the one that holds it, in files of their own, too.
#[test]
fn a_private_module_is_open_to_the_files_below() {
    let inner = format!("mod inner {{\n{RS}}}\n");
    let empty = "mod inner {}\n";
    let x1 = "pub fn x1() -> i32 {\n    1\n}\n";
    let at_x = format!("{x1}{RS}");
    let below = "use super::inner::run;\npub fn go() -> i32 {\n    run(1)\n}\n";
    let alone = "pub fn go() -> i32 {\n    1\n}\n";
    let user = "use crate::a::run;\npub fn go() -> i32 {\n    run(1)\n}\n";
    let none = "pub const U: i32 = 1;\n";
    let passed = "pub use crate::x::run;\n";
    let names = "under which names it is exported is not known";
    let open = "whether src/a.rs re-exports it is not known";
    let mut bad = Vec::new();
    // label, a.rs at base, a/b.rs, u.rs, a.rs and x.rs at head, exit code, what is said of run
    for (label, a, child, u, a_now, x_now, code, words) in [
        (
            "top",
            format!("pub mod b;\n{inner}"),
            below,
            none,
            format!("pub mod b;\n{empty}{RS}"),
            x1,
            1,
            names,
        ),
        (
            "passed",
            format!("pub mod b;\n{inner}"),
            below,
            none,
            format!("pub mod b;\n{empty}{passed}"),
            &at_x,
            1,
            open,
        ),
        (
            "nothing",
            format!("pub mod b;\n{inner}"),
            below,
            none,
            format!("pub mod b;\n{empty}"),
            &at_x,
            1,
            "src/a.rs does not re-export it",
        ),
        (
            "uncounted",
            format!("pub mod b;\n{inner}"),
            below,
            none,
            format!("pub mod b;\n{empty}"),
            &at_x,
            1,
            "are not counted",
        ),
        (
            "self-top",
            format!("pub mod b;\npub(self) {inner}"),
            below,
            none,
            format!("pub mod b;\n{empty}{RS}"),
            x1,
            1,
            names,
        ),
        (
            "crate-top",
            format!("pub mod b;\npub(crate) {inner}"),
            below,
            none,
            format!("pub mod b;\n{empty}{RS}"),
            x1,
            1,
            "no longer exported as inner::run",
        ),
        (
            "pub-top",
            format!("pub mod b;\npub {inner}"),
            below,
            none,
            format!("pub mod b;\n{empty}{RS}"),
            x1,
            1,
            "no longer exported as inner::run",
        ),
        (
            "no-child-top",
            inner.clone(),
            "",
            none,
            format!("{empty}{RS}"),
            x1,
            0,
            "",
        ),
        (
            "no-child-passed",
            inner.clone(),
            "",
            none,
            format!("{empty}{passed}"),
            &at_x,
            0,
            "",
        ),
        (
            "not-below",
            format!("pub mod b;\npub mod p {{\n{inner}}}\n"),
            alone,
            none,
            format!("pub mod b;\npub mod p {{}}\n{RS}"),
            x1,
            0,
            "",
        ),
        (
            "stays",
            format!("pub mod b;\n{inner}"),
            below,
            none,
            format!("pub mod b;\n{}", inner.replace("a * 9", "a * 8")),
            x1,
            0,
            "",
        ),
        (
            "passed-before",
            format!("pub mod b;\npub use inner::run;\n{inner}"),
            alone,
            user,
            format!("pub mod b;\n{empty}{passed}"),
            &at_x,
            1,
            "; src/a.rs re-exports it",
        ),
    ] {
        let mut base: Vec<(&str, &str)> = crate_of(&[]);
        base.retain(|f| f.0 != "src/u.rs");
        base.extend([("src/a.rs", a.as_str()), ("src/u.rs", u)]);
        if !child.is_empty() {
            base.push(("src/a/b.rs", child));
        }
        let (got, lost, data) = blast(
            &format!("below-{label}"),
            &base,
            &[("src/a.rs", &a_now), ("src/x.rs", x_now)],
        );
        let rows = data["symbols"].as_array().unwrap().iter();
        let said: String = rows
            .filter(|s| s["target"].as_str().unwrap().contains(":run"))
            .map(|s| s["reasons"].to_string())
            .collect();
        if got != code || !said.contains(words) {
            bad.push(format!(
                "CASE {label}: exit {got}, not {code}: {said} {lost}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// A private module of a file is open to the files below the module that holds it, and to no other: proven by the "mod"
/// lines between them, else not known.
#[test]
fn a_file_below_may_pass_on_what_a_private_module_holds() {
    let user = |path: &str| {
        leak(format!(
            "use crate::{path}::run;\npub fn go() -> i32 {{\n    run(1)\n}}\n"
        ))
    };
    let x1 = "pub fn x1() -> i32 {\n    1\n}\n";
    let with = |mods: &str| leak(format!("{mods}{x1}"));
    let inner = format!("mod inner {{\n{RS}}}\n");
    let holds = |mods: &str| leak(format!("{mods}{x1}{inner}"));
    let lib =
        "pub mod a;\npub mod mid;\npub mod u;\npub mod x;\npub mod xy;\npub mod y;\npub mod z;\n";
    let by_path = "#[path = \"x/c.rs\"]\npub mod c;\n";
    let elsewhere = "#[path = \"other/c1.rs\"]\npub mod c;\n";
    let raw = "#[path = r\"x/c.rs\"]\npub mod c;\n";
    let raw_marks = "#[path = r#\"x/c.rs\"#]\npub mod c;\n";
    let raw_elsewhere = "#[path = r\"other/c1.rs\"]\npub mod c;\n";
    let in_cfg = "#[cfg_attr(all(), path = \"x/c.rs\")]\npub mod c;\n";
    let in_cfg_nested =
        "#[cfg_attr(any(unix, feature = \"z\"), path = r\"x/c.rs\",)]\npub mod c;\n";
    let in_cfg_elsewhere = "#[cfg_attr(all(), path = \"other/c1.rs\")]\npub mod c;\n";
    let in_cfg_two = "#[cfg_attr(unix, path = \"x/c.rs\")]\n#[cfg_attr(windows, path = \"other/c1.rs\")]\npub mod c;\n";
    let in_cfg_more = "#[cfg_attr(all(), path = \"x/c.rs\", allow(unused))]\npub mod c;\n";
    let in_cfg_off = "#[cfg_attr(all(), cfg(any()), path = \"x/c.rs\")]\npub mod c;\n";
    let line_comment = "// #[path = \"x/c.rs\"]\n#[path = \"other/c1.rs\"]\npub mod c;\n";
    let block_comment = "/* #[path = \"x/c.rs\"] */\n#[path = \"other/c1.rs\"]\npub mod c;\n";
    let in_string =
        "#[doc = r##\"#[path = \"x/c.rs\"]\"##]\n#[path = \"other/c1.rs\"]\npub mod c;\n";
    let root =
        "pub mod a;\npub mod c;\npub mod mid;\npub mod u;\npub mod x;\npub mod y;\npub mod z;\n";
    let root_holds = leak(format!("{root}{inner}"));
    // the program has a module of that name, too, with another function: c.rs belongs to both crates
    let program =
        "mod c;\nmod inner {\n    pub fn run(a: i32) -> i32 {\n        a\n    }\n}\nfn main() {}\n";
    let at_root = "pub use crate::inner::*;\n";
    let nested = |c: &str| leak(format!("pub mod c;\n{x1}pub mod p {{\n{c}{inner}}}\n"));
    let star = "pub use crate::x::inner::*;\n";
    let far = "pub use crate::x::p::inner::*;\n";
    let (gives, open) = ("re-exports it\"", "re-exports it is not known");
    let conditions = "under the same #[cfg] conditions is not known";
    let (kept, unknown, conditional) = ((0, gives), (2, open), (2, conditions));
    let mut bad = Vec::new();
    // label, more files at base, the file that holds inner and its text at head, the file that passes run on and how,
    // the path of the user, exit code and sentence
    type Below<'a> = (
        &'a str,
        Vec<(&'static str, &'static str)>,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        (i32, &'a str),
    );
    let cases: Vec<Below> = vec![
        (
            "star",
            vec![("src/x.rs", with("pub mod c;\n"))],
            "src/x.rs",
            holds("pub mod c;\n"),
            "src/x/c.rs",
            star,
            "x::c",
            kept,
        ),
        (
            "name",
            vec![("src/x.rs", with("pub mod c;\n"))],
            "src/x.rs",
            holds("pub mod c;\n"),
            "src/x/c.rs",
            "pub use crate::x::inner::run;\n",
            "x::c",
            kept,
        ),
        (
            "super-star",
            vec![("src/x.rs", with("pub mod c;\n"))],
            "src/x.rs",
            holds("pub mod c;\n"),
            "src/x/c.rs",
            "pub use super::inner::*;\n",
            "x::c",
            unknown,
        ),
        (
            "super-name",
            vec![("src/x.rs", with("pub mod c;\n"))],
            "src/x.rs",
            holds("pub mod c;\n"),
            "src/x/c.rs",
            "pub use super::inner::run;\n",
            "x::c",
            unknown,
        ),
        (
            "mod-rs",
            vec![("src/x/mod.rs", with("pub mod c;\n"))],
            "src/x/mod.rs",
            holds("pub mod c;\n"),
            "src/x/c.rs",
            star,
            "x::c",
            kept,
        ),
        (
            "mod-rs-super",
            vec![("src/x/mod.rs", with("pub mod c;\n"))],
            "src/x/mod.rs",
            holds("pub mod c;\n"),
            "src/x/c.rs",
            "pub use super::inner::*;\n",
            "x::c",
            kept,
        ),
        (
            "two-below",
            vec![
                ("src/x.rs", with("pub mod c;\n")),
                ("src/x/c.rs", "pub mod d;\n"),
            ],
            "src/x.rs",
            holds("pub mod c;\n"),
            "src/x/c/d.rs",
            star,
            "x::c::d",
            kept,
        ),
        (
            "sibling",
            vec![
                ("src/lib.rs", lib),
                ("src/x.rs", x1),
                ("src/xy.rs", "pub mod c;\n"),
            ],
            "src/x.rs",
            holds(""),
            "src/xy/c.rs",
            star,
            "xy::c",
            unknown,
        ),
        (
            "by-path",
            vec![("src/x.rs", with(by_path))],
            "src/x.rs",
            holds(by_path),
            "src/x/c.rs",
            star,
            "x::c",
            kept,
        ),
        (
            "by-path-name",
            vec![("src/x.rs", with(by_path))],
            "src/x.rs",
            holds(by_path),
            "src/x/c.rs",
            "pub use crate::x::inner::run;\n",
            "x::c",
            kept,
        ),
        (
            "by-path-comment",
            vec![("src/x.rs", with(line_comment)), ("src/other/c1.rs", RS)],
            "src/x.rs",
            holds(line_comment),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "by-path-block-comment",
            vec![("src/x.rs", with(block_comment)), ("src/other/c1.rs", RS)],
            "src/x.rs",
            holds(block_comment),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "by-path-string",
            vec![("src/x.rs", with(in_string)), ("src/other/c1.rs", RS)],
            "src/x.rs",
            holds(in_string),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "path-raw",
            vec![("src/x.rs", with(raw))],
            "src/x.rs",
            holds(raw),
            "src/x/c.rs",
            star,
            "x::c",
            kept,
        ),
        (
            "path-raw-name",
            vec![("src/x.rs", with(raw))],
            "src/x.rs",
            holds(raw),
            "src/x/c.rs",
            "pub use crate::x::inner::run;\n",
            "x::c",
            kept,
        ),
        (
            "path-raw-marks",
            vec![("src/x.rs", with(raw_marks))],
            "src/x.rs",
            holds(raw_marks),
            "src/x/c.rs",
            star,
            "x::c",
            kept,
        ),
        (
            "path-cfg",
            vec![("src/x.rs", with(in_cfg))],
            "src/x.rs",
            holds(in_cfg),
            "src/x/c.rs",
            star,
            "x::c",
            kept,
        ),
        (
            "path-cfg-name",
            vec![("src/x.rs", with(in_cfg))],
            "src/x.rs",
            holds(in_cfg),
            "src/x/c.rs",
            "pub use crate::x::inner::run;\n",
            "x::c",
            kept,
        ),
        (
            "path-cfg-nested",
            vec![("src/x.rs", with(in_cfg_nested))],
            "src/x.rs",
            holds(in_cfg_nested),
            "src/x/c.rs",
            star,
            "x::c",
            kept,
        ),
        (
            "path-raw-elsewhere",
            vec![("src/x.rs", with(raw_elsewhere)), ("src/other/c1.rs", RS)],
            "src/x.rs",
            holds(raw_elsewhere),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "path-cfg-elsewhere",
            vec![
                ("src/x.rs", with(in_cfg_elsewhere)),
                ("src/other/c1.rs", RS),
            ],
            "src/x.rs",
            holds(in_cfg_elsewhere),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "path-cfg-two",
            vec![("src/x.rs", with(in_cfg_two)), ("src/other/c1.rs", RS)],
            "src/x.rs",
            holds(in_cfg_two),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "path-cfg-more",
            vec![("src/x.rs", with(in_cfg_more)), ("src/other/c1.rs", RS)],
            "src/x.rs",
            holds(in_cfg_more),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "path-cfg-off",
            vec![("src/x.rs", with(in_cfg_off)), ("src/other/c1.rs", RS)],
            "src/x.rs",
            holds(in_cfg_off),
            "src/x/c.rs",
            star,
            "x::c",
            unknown,
        ),
        (
            "by-path-elsewhere",
            vec![("src/x.rs", with(elsewhere))],
            "src/x.rs",
            holds(elsewhere),
            "src/other/c1.rs",
            star,
            "x::c",
            (1, open),
        ),
        (
            "below-holder-by-path",
            vec![(
                "src/x.rs",
                with("pub mod c;\npub mod p {\n#[path = \"e.rs\"]\npub mod e;\n}\n"),
            )],
            "src/x.rs",
            nested("#[path = \"e.rs\"]\npub mod e;\n"),
            "src/x/p/e.rs",
            far,
            "x::p::e",
            unknown,
        ),
        (
            "beside-holder",
            vec![("src/x.rs", with("pub mod c;\n"))],
            "src/x.rs",
            nested(""),
            "src/x/c.rs",
            far,
            "x::c",
            unknown,
        ),
        (
            "below-holder",
            vec![("src/x.rs", with("pub mod c;\npub mod p {\npub mod e;\n}\n"))],
            "src/x.rs",
            nested("pub mod e;\n"),
            "src/x/p/e.rs",
            far,
            "x::p::e",
            conditional,
        ),
        (
            "root-star",
            vec![("src/lib.rs", root)],
            "src/lib.rs",
            root_holds,
            "src/c.rs",
            at_root,
            "c",
            kept,
        ),
        (
            "root-two-below",
            vec![("src/lib.rs", root), ("src/c.rs", "pub mod d;\n")],
            "src/lib.rs",
            root_holds,
            "src/c/d.rs",
            at_root,
            "c::d",
            kept,
        ),
        (
            "root-two-crates",
            vec![("src/lib.rs", root), ("src/main.rs", program)],
            "src/lib.rs",
            root_holds,
            "src/c.rs",
            at_root,
            "c",
            unknown,
        ),
    ];
    for (label, more, holder, text, front, passes, path, want) in cases {
        let mut base = crate_of(&more);
        base.retain(|f| f.0 != "src/u.rs" && (f.0 != "src/x.rs" || holder != "src/x/mod.rs"));
        base.extend([
            ("src/a.rs", "pub const A: i32 = 1;\n"),
            ("src/u.rs", user(path)),
        ]);
        if label.starts_with("below-holder") {
            base.push(("src/x/c.rs", "pub const C: i32 = 1;\n"));
        }
        base.push((leak(front.to_string()), RS));
        let (code, _, data) = blast(
            &format!("child-{label}"),
            &base,
            &[(holder, text), (front, passes)],
        );
        let rows = data["symbols"].as_array().unwrap().iter();
        let said: String = rows
            .filter(|s| s["target"].as_str().unwrap().contains(":run"))
            .map(|s| s["reasons"].to_string())
            .collect();
        if code != want.0 || !said.contains(want.1) {
            bad.push(format!("CASE {label}: exit {code}, not {want:?}: {said}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// "= void 0" on a condition after the value may take it back; only a value set whatever happens after it settles that.
#[test]
fn a_condition_that_takes_a_value_back_is_told() {
    let f = "function zapit() {\n  return 1;\n}\nfunction g() {\n  return 2;\n}\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let on = |c: &str, body: &str| format!("if (globalThis.{c}) {{\n{body}}}\n");
    let real = "exports.zapit = zapit;\n";
    let void = "exports.zapit = void 0;\n";
    let undefined = "exports.zapit = undefined;\n";
    let whole = "module.exports.zapit = zapit;\n";
    let whole_void = "module.exports.zapit = void 0;\n";
    let both = format!("{real}{void}");
    let turned = format!("{void}{real}");
    let taken = format!("{real}{}", on("a", void));
    let told = || Want(1, "unknown", &["src/m.js", "not known", "zapit"]);
    let quiet = || Want(0, "none", &[]);
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        ("void", real.to_string(), taken.clone(), told()),
        (
            "undefined",
            real.to_string(),
            format!("{real}{}", on("a", undefined)),
            told(),
        ),
        (
            "module",
            whole.to_string(),
            format!("{whole}{}", on("a", whole_void)),
            told(),
        ),
        ("one-if", on("a", real), on("a", &both), told()),
        (
            "two-ifs",
            on("a", real),
            format!("{}{}", on("a", real), on("b", void)),
            told(),
        ),
        (
            "real-on-condition-last",
            real.to_string(),
            format!("{taken}{}", on("b", real)),
            told(),
        ),
        ("umd", umd(real), umd(&both), told()),
        ("umd-turned", umd(&turned), umd(&both), told()),
        ("before-in-one-if", on("a", real), on("a", &turned), quiet()),
        ("before-in-umd", umd(real), umd(&turned), quiet()),
        (
            "real-last",
            real.to_string(),
            format!("{taken}{real}"),
            quiet(),
        ),
        (
            "on-both-sides",
            taken.clone(),
            format!("{taken}// n\n"),
            quiet(),
        ),
        ("goes", taken.clone(), real.to_string(), quiet()),
        // nothing is lost in these two: named as limits
        (
            "else",
            on("a", real),
            format!("if (globalThis.a) {{\n{real}}} else {{\n{void}}}\n"),
            told(),
        ),
        (
            "void-then-real",
            real.to_string(),
            format!("{real}{}", on("a", &turned)),
            told(),
        ),
    ] {
        cases.push((label, vec![m(&base), user], vec![m(&head)], want));
    }
    cases.push(("unused", vec![m(real)], vec![m(&taken)], told()));
    quiet_when_marked(
        &mut cases,
        &["before-in-one-if", "real-last", "goes", "before-in-umd"],
    );
    run("after", &cases);
}

/// A module passed on as a whole is a value by the form of the statements, whatever the module holds.
#[test]
fn a_whole_module_is_a_value_unless_it_is_given_as_a_type() {
    let w = "export const w = 1;\n";
    let user = (
        "src/u.ts",
        "import { zobj } from \"./a\";\nexport const n = zobj.v;\n",
    );
    let all = "import * as zobj from \"./o\";\n";
    let required = "import zobj = require(\"./o\");\n";
    let forms = [
        ("require", format!("{required}export {{ zobj }};\n"), true),
        ("star", format!("{all}export {{ zobj }};\n"), true),
        (
            "star-as",
            "import * as x from \"./o\";\nexport { x as zobj };\n".to_string(),
            true,
        ),
        (
            "type-require",
            "import type zobj = require(\"./o\");\nexport { zobj };\n".to_string(),
            false,
        ),
        (
            "type-star",
            "import type * as zobj from \"./o\";\nexport { zobj };\n".to_string(),
            false,
        ),
        (
            "require-type-list",
            format!("{required}export type {{ zobj }};\n"),
            false,
        ),
        (
            "require-type-item",
            format!("{required}export {{ type zobj }};\n"),
            false,
        ),
        (
            "star-type-list",
            format!("{all}export type {{ zobj }};\n"),
            false,
        ),
        (
            "star-type-item",
            format!("{all}export {{ type zobj }};\n"),
            false,
        ),
    ];
    let mut cases: Vec<Case> = Vec::new();
    for (holds, o) in [
        ("const", "export const v = 1;\n"),
        (
            "function",
            "export function v(): number {\n  return 1;\n}\n",
        ),
        (
            "pair",
            "export interface v {\n  a: number;\n}\nexport const v = 1;\n",
        ),
    ] {
        for (label, head, value) in &forms {
            cases.push((
                leak(format!("{holds}-{label}")),
                vec![
                    ("src/o.ts", o),
                    (
                        "src/a.ts",
                        leak(format!("export import zobj = require(\"./o\");\n{w}")),
                    ),
                    user,
                ],
                vec![("src/a.ts", leak(format!("{head}{w}")))],
                if *value {
                    Want(0, "none", &[])
                } else {
                    Want(1, "unknown", &["src/a.ts", "not known", "zobj"])
                },
            ));
        }
    }
    run("whole", &cases);
}

/// "import o = require()" of a file that ends with "export =" gives what that file assigns: it may be a type only.
#[test]
fn a_required_module_that_assigns_a_type_is_no_value() {
    let w = "export const w = 1;\n";
    let table = "const box = { zapit: 1, e: 2 };\n";
    let user = (
        "src/u.ts",
        "import { zapit } from \"./a\";\nexport const n = zapit;\n",
    );
    let given = "import zapit = require(\"./t\");\nexport { zapit };\n";
    let mut cases: Vec<Case> = Vec::new();
    for (form, base, rest) in [
        (
            "parts",
            format!("{table}export const {{ zapit, e }} = box;\n"),
            format!("{table}export const {{ e }} = box;\n"),
        ),
        (
            "import",
            format!("export import zapit = require(\"./o\");\n{w}"),
            w.to_string(),
        ),
    ] {
        for (label, t, value) in [
            (
                "interface",
                "interface I {\n  x: number;\n}\nexport = I;\n",
                false,
            ),
            ("alias", "type I = { x: number };\nexport = I;\n", false),
            ("const", "const I = { x: 1 };\nexport = I;\n", true),
            (
                "function",
                "function I(): number {\n  return 1;\n}\nexport = I;\n",
                true,
            ),
            (
                "pair",
                "interface I {\n  x: number;\n}\nconst I = { x: 1 };\nexport = I;\n",
                true,
            ),
            ("class", "class I {}\nexport = I;\n", true),
            ("enum", "enum I {\n  A,\n}\nexport = I;\n", true),
            (
                "imported",
                "import I = require(\"./o\");\nexport = I;\n",
                false,
            ),
        ] {
            cases.push((
                leak(format!("{form}-{label}")),
                vec![
                    ("src/o.ts", "export const v = 1;\n"),
                    ("src/t.ts", t),
                    ("src/a.ts", leak(base.clone())),
                    user,
                ],
                vec![("src/a.ts", leak(format!("{given}{rest}")))],
                if value {
                    Want(0, "none", &[])
                } else {
                    Want(1, "unknown", &["src/a.ts", "not known", "zapit"])
                },
            ));
        }
    }
    run("assigned", &cases);
}

/// The same when the import itself is exported: "export import x = require()".
#[test]
fn an_exported_import_that_assigns_a_type_is_no_value() {
    let w = "export const w = 1;\n";
    let table = "const box = { zapit: 1, e: 2 };\n";
    let user = (
        "src/u.ts",
        "import { zapit } from \"./a\";\nexport const n = zapit;\n",
    );
    let given = "export import zapit = require(\"./t\");\n";
    let mut cases: Vec<Case> = Vec::new();
    for (form, base, rest) in [
        (
            "parts",
            format!("{table}export const {{ zapit, e }} = box;\n"),
            format!("{table}export const {{ e }} = box;\n"),
        ),
        (
            "import",
            format!("export import zapit = require(\"./o\");\n{w}"),
            w.to_string(),
        ),
    ] {
        for (label, t, value) in [
            (
                "interface",
                "interface I {\n  x: number;\n}\nexport = I;\n",
                false,
            ),
            ("alias", "type I = { x: number };\nexport = I;\n", false),
            ("const", "const I = { x: 1 };\nexport = I;\n", true),
            (
                "function",
                "function I(): number {\n  return 1;\n}\nexport = I;\n",
                true,
            ),
            (
                "pair",
                "interface I {\n  x: number;\n}\nconst I = { x: 1 };\nexport = I;\n",
                true,
            ),
            ("no-assignment", "export const x = 1;\n", true),
        ] {
            cases.push((
                leak(format!("{form}-{label}")),
                vec![
                    ("src/o.ts", "export const v = 1;\n"),
                    ("src/t.ts", t),
                    ("src/a.ts", leak(base.clone())),
                    user,
                ],
                vec![("src/a.ts", leak(format!("{given}{rest}")))],
                if value {
                    Want(0, "none", &[])
                } else {
                    Want(1, "unknown", &["src/a.ts", "not known", "zapit"])
                },
            ));
        }
    }
    run("direct", &cases);
}

/// Whatever may not run counts as a condition: a branch, a loop, a try block, a function.
#[test]
fn every_form_that_may_not_run_can_take_a_value_back() {
    let f = "function zapit() {\n  return 1;\n}\n";
    let real = "exports.zapit = zapit;\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{real}{t}")));
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let told = || Want(1, "unknown", &["src/m.js", "not known", "zapit"]);
    let quiet = || Want(0, "none", &[]);
    let mut cases: Vec<Case> = Vec::new();
    for (label, unused, text) in [
        (
            "and",
            "and-unused",
            "globalThis.h && (exports.zapit = void 0);\n",
        ),
        (
            "ternary",
            "ternary-unused",
            "globalThis.h ? (exports.zapit = void 0) : 0;\n",
        ),
        (
            "switch",
            "switch-unused",
            "switch (globalThis.h) {\n  case 1:\n    exports.zapit = void 0;\n}\n",
        ),
        (
            "loop",
            "loop-unused",
            "for (const i of [1]) {\n  exports.zapit = void 0;\n}\n",
        ),
        (
            "try",
            "try-unused",
            "try {\n  exports.zapit = void 0;\n} catch (e) {}\n",
        ),
        (
            "called",
            "called-unused",
            "function off() {\n  exports.zapit = void 0;\n}\noff();\n",
        ),
        (
            "brackets",
            "brackets-unused",
            "if (globalThis.h) {\n  exports[\"zapit\"] = void 0;\n}\n",
        ),
        // whether it is called is not followed: a limit
        (
            "never-called",
            "never-called-unused",
            "function off() {\n  exports.zapit = void 0;\n}\n",
        ),
    ] {
        cases.push((label, vec![m(""), user], vec![m(text)], told()));
        cases.push((unused, vec![m("")], vec![m(text)], told()));
    }
    cases.push((
        "block",
        vec![m(""), user],
        vec![m("{\n  exports.zapit = void 0;\n}\n")],
        Want(2, "exportedSymbols", &["src/m.js:zapit"]),
    ));
    cases.push((
        "try-then-real",
        vec![m(""), user],
        vec![m(
            "try {\n  exports.zapit = void 0;\n} catch (e) {}\nexports.zapit = zapit;\n",
        )],
        quiet(),
    ));
    cases.push((
        "never-a-value",
        vec![m(""), user],
        vec![m("try {\n  exports.zz = void 0;\n} catch (e) {}\n")],
        quiet(),
    ));
    quiet_when_marked(&mut cases, &["try-then-real", "never-a-value"]);
    run("forms", &cases);
}

/// pub(self), pub(super) and pub(in path) open a module only as far as they say.
#[test]
fn a_module_is_open_as_far_as_it_says() {
    let x1 = "pub fn x1() -> i32 {\n    1\n}\n";
    let inner = |vis: &str| format!("{vis} mod inner {{\n{RS}}}\n");
    let holds = |vis: &str| leak(format!("{x1}{}", inner(vis)));
    let user = |path: &str| {
        leak(format!(
            "use crate::{path}::run;\npub fn go() -> i32 {{\n    run(1)\n}}\n"
        ))
    };
    let a = "pub const A: i32 = 1;\n";
    let mods = leak(format!("pub mod c;\npub mod y;\n{x1}"));
    let deep = leak(format!("{x1}{}", inner("pub(super)")));
    let in_p = leak(format!("{x1}pub mod p {{\n{}}}\n", inner("pub(super)")));
    let star = "pub use crate::x::inner::*;\n";
    let name = "pub use crate::x::inner::run;\n";
    let far = "pub use crate::x::y::inner::*;\n";
    let (kept, open) = (0, 2);
    let mut bad = Vec::new();
    // label, more files at base, the holder of inner and its text at head, the file that passes run on and how, the
    // path of the user, exit code
    type Open<'a> = (
        &'a str,
        Vec<(&'static str, &'static str)>,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        i32,
    );
    let cases: Vec<Open> = vec![
        (
            "in-path",
            vec![],
            "src/x.rs",
            holds("pub(in crate::x)"),
            "src/a.rs",
            star,
            "a",
            open,
        ),
        (
            "in-path-name",
            vec![],
            "src/x.rs",
            holds("pub(in crate::x)"),
            "src/a.rs",
            name,
            "a",
            open,
        ),
        (
            "self",
            vec![],
            "src/x.rs",
            holds("pub(self)"),
            "src/a.rs",
            star,
            "a",
            open,
        ),
        (
            "self-name",
            vec![],
            "src/x.rs",
            holds("pub(self)"),
            "src/a.rs",
            name,
            "a",
            open,
        ),
        (
            "super",
            vec![],
            "src/x.rs",
            holds("pub(super)"),
            "src/a.rs",
            star,
            "a",
            kept,
        ),
        (
            "super-name",
            vec![],
            "src/x.rs",
            holds("pub(super)"),
            "src/a.rs",
            name,
            "a",
            kept,
        ),
        (
            "crate",
            vec![],
            "src/x.rs",
            holds("pub(crate)"),
            "src/a.rs",
            star,
            "a",
            kept,
        ),
        (
            "crate-name",
            vec![],
            "src/x.rs",
            holds("pub(crate)"),
            "src/a.rs",
            name,
            "a",
            kept,
        ),
        (
            "in-crate",
            vec![],
            "src/x.rs",
            holds("pub(in crate)"),
            "src/a.rs",
            star,
            "a",
            kept,
        ),
        (
            "pub",
            vec![],
            "src/x.rs",
            holds("pub"),
            "src/a.rs",
            star,
            "a",
            kept,
        ),
        (
            "super-deep",
            vec![("src/x.rs", mods), ("src/x/y.rs", x1), ("src/x/c.rs", a)],
            "src/x/y.rs",
            deep,
            "src/a.rs",
            far,
            "a",
            open,
        ),
        (
            "super-deep-below",
            vec![("src/x.rs", mods), ("src/x/y.rs", x1), ("src/a.rs", a)],
            "src/x/y.rs",
            deep,
            "src/x/c.rs",
            far,
            "x::c",
            kept,
        ),
        (
            "super-in-module",
            vec![],
            "src/x.rs",
            in_p,
            "src/a.rs",
            "pub use crate::x::p::inner::*;\n",
            "a",
            open,
        ),
    ];
    for (label, more, holder, text, front, passes, path, want) in cases {
        let mut base = crate_of(&more);
        base.retain(|f| f.0 != "src/u.rs");
        base.push(("src/u.rs", user(path)));
        base.push((leak(front.to_string()), RS));
        let (code, _, data) = blast(
            &format!("vis-{label}"),
            &base,
            &[(holder, text), (front, passes)],
        );
        let rows = data["symbols"].as_array().unwrap().iter();
        let said: String = rows
            .filter(|s| s["target"].as_str().unwrap().contains(":run"))
            .map(|s| s["reasons"].to_string())
            .collect();
        let words = if want == kept {
            format!("; {front} re-exports it")
        } else {
            format!("whether {front} re-exports it is not known")
        };
        if code != want || !said.contains(&words) {
            bad.push(format!("CASE {label}: exit {code}, not {want}: {said}"));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// The text does not show when the body of a function runs: "= void 0" in one may take a value back wherever it stands.
#[test]
fn a_function_may_take_a_value_back_wherever_it_stands() {
    let f = "function zapit() {\n  return 1;\n}\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let on = |c: &str, body: &str| format!("if (globalThis.{c}) {{\n{body}}}\n");
    let body = |b: &str| format!("function off() {{\n  {b}\n}}\n");
    let void = "exports.zapit = void 0;\n";
    let real = "exports.zapit = zapit;\n";
    let whole = "module.exports = { zapit };\n";
    let rejoin = "exports = module.exports;\n";
    let chained = "exports = module.exports = { zapit };\n";
    let call = "off();\n";
    let off = body("exports.zapit = void 0;");
    let off2 = off.replace("off", "off2");
    let off_whole = body("module.exports.zapit = void 0;");
    let told = || Want(1, "unknown", &["src/m.js", "not known", "zapit"]);
    let open = || Want(1, "unknown", &["src/m.js", "not known"]);
    let quiet = || Want(0, "none", &[]);
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        (
            "above",
            real.to_string(),
            format!("{off}{real}{call}"),
            told(),
        ),
        (
            "below",
            real.to_string(),
            format!("{real}{off}{call}"),
            told(),
        ),
        (
            "arrow",
            real.to_string(),
            format!("const off = () => {{\n  {void}}};\n{real}{call}"),
            told(),
        ),
        (
            "method",
            real.to_string(),
            format!("const o = {{\n  off() {{\n    {void}  }},\n}};\n{real}o.off();\n"),
            told(),
        ),
        (
            "static",
            real.to_string(),
            format!("class K {{\n  static off() {{\n    {void}  }}\n}}\n{real}K.off();\n"),
            told(),
        ),
        (
            "constructor",
            real.to_string(),
            format!("class K {{\n  constructor() {{\n    {void}  }}\n}}\n{real}new K();\n"),
            told(),
        ),
        (
            "getter",
            real.to_string(),
            format!(
                "const o = {{\n  get x() {{\n    {void}    return 1;\n  }},\n}};\n{real}o.x;\n"
            ),
            told(),
        ),
        (
            "setter",
            real.to_string(),
            format!("const o = {{\n  set x(v) {{\n    {void}  }},\n}};\n{real}o.x = 1;\n"),
            told(),
        ),
        (
            "nested",
            real.to_string(),
            format!("function out() {{\n{off}{call}}}\n{real}out();\n"),
            told(),
        ),
        (
            "undefined",
            real.to_string(),
            format!("{}{real}{call}", body("exports.zapit = undefined;")),
            told(),
        ),
        (
            "alias-module-above",
            format!("const e = module.exports;\n{real}"),
            format!(
                "const e = module.exports;\n{}{real}{call}",
                body("e.zapit = void 0;")
            ),
            told(),
        ),
        (
            "moves-back",
            format!("{off}{real}"),
            format!("{real}{off}"),
            quiet(),
        ),
        // e is still the old object and nothing is lost: a limit
        (
            "alias-of-the-old-object",
            format!("const e = exports;\n{whole}"),
            format!(
                "const e = exports;\n{}{whole}{call}",
                body("e.zapit = void 0;")
            ),
            told(),
        ),
        (
            "alias-above",
            format!("const e = exports;\n{real}"),
            format!(
                "const e = exports;\n{}{real}{call}",
                body("e.zapit = void 0;")
            ),
            told(),
        ),
        (
            "parameter-above",
            real.to_string(),
            format!("function off(x = (exports.zapit = void 0)) {{}}\n{real}{call}"),
            told(),
        ),
        (
            "module",
            real.to_string(),
            format!("{off_whole}{real}{call}"),
            told(),
        ),
        (
            "call-on-condition",
            real.to_string(),
            format!("{off}{real}{}", on("a", call)),
            told(),
        ),
        (
            "void-on-condition",
            real.to_string(),
            format!("{}{real}{call}", body(&on("a", void))),
            told(),
        ),
        ("umd", umd(real), umd(&format!("{off}{real}{call}")), told()),
        // nothing is lost in these four: a limit
        (
            "never-called",
            real.to_string(),
            format!("{off}{real}"),
            told(),
        ),
        (
            "called-before",
            real.to_string(),
            format!("{off}{call}{real}"),
            told(),
        ),
        (
            "real-after-call",
            real.to_string(),
            format!("{off}{real}{call}{real}"),
            told(),
        ),
        (
            "real-in-the-body",
            real.to_string(),
            format!("{real}{}{call}", body(&format!("{void}{real}"))),
            told(),
        ),
        // the number of places counts
        (
            "below-and-if",
            format!("{real}{off}"),
            format!("{real}{off}{}", on("a", void)),
            told(),
        ),
        (
            "above-and-if",
            format!("{off}{real}"),
            format!("{off}{real}{}", on("a", void)),
            told(),
        ),
        (
            "above-and-another",
            format!("{off}{real}"),
            format!("{off}{off2}{real}off2();\n"),
            told(),
        ),
        (
            "if-and-another",
            format!("{real}{}", on("a", void)),
            format!("{real}{}{}", on("a", void), on("b", void)),
            told(),
        ),
        // a place in a body and one on a condition are two kinds
        (
            "above-to-if",
            format!("{off}{real}"),
            format!("{real}{}", on("a", void)),
            told(),
        ),
        (
            "below-to-if",
            format!("{real}{off}"),
            format!("{real}{}", on("a", void)),
            told(),
        ),
        (
            "if-to-above",
            format!("{real}{}", on("a", void)),
            format!("{off}{real}{call}"),
            told(),
        ),
        (
            "if-to-below",
            format!("{real}{}", on("a", void)),
            format!("{real}{off}{call}"),
            told(),
        ),
        (
            "if-moves-below",
            format!("{}{real}", on("a", void)),
            format!("{real}{}", on("a", void)),
            told(),
        ),
        // nothing is lost in this one: a limit
        (
            "if-to-never-called",
            format!("{real}{}", on("a", void)),
            format!("{real}{off}"),
            told(),
        ),
        // a limit: the value is lost and nothing is said, as one place of a kind stands for another
        (
            "replaced-by-called",
            format!("{off}{real}"),
            format!("{off2}{real}off2();\n"),
            quiet(),
        ),
        (
            "moves",
            format!("{real}{off}"),
            format!("{off}{real}"),
            quiet(),
        ),
        (
            "fewer",
            format!("{real}{off}{}", on("a", void)),
            format!("{real}{off}"),
            quiet(),
        ),
        (
            "equal",
            format!("{off}{real}"),
            format!("{off}{real}exports.other = 1;\n"),
            quiet(),
        ),
        (
            "never-a-value",
            real.to_string(),
            format!("{}{real}{call}", body("exports.zz = void 0;")),
            quiet(),
        ),
        (
            "on-the-spot",
            real.to_string(),
            format!("(function () {{\n  {void}}})();\n{real}"),
            quiet(),
        ),
        (
            "top-first",
            real.to_string(),
            format!("{void}{real}"),
            quiet(),
        ),
        // the object is replaced below the body
        (
            "whole-void",
            whole.to_string(),
            format!("{off_whole}{whole}{call}"),
            told(),
        ),
        (
            "whole-delete",
            whole.to_string(),
            format!("{}{whole}{call}", body("delete module.exports.zapit;")),
            open(),
        ),
        (
            "whole-empty",
            whole.to_string(),
            format!("{}{whole}{call}", body("module.exports = {};")),
            open(),
        ),
        (
            "whole-bare",
            whole.to_string(),
            format!("{off}{whole}{call}"),
            quiet(),
        ),
        (
            "whole-rejoined",
            format!("{whole}{rejoin}"),
            format!("{off}{whole}{rejoin}{call}"),
            told(),
        ),
        // joined above: the assignment below parts the two again
        (
            "whole-rejoined-above",
            format!("{rejoin}{whole}"),
            format!("{off}{rejoin}{whole}{call}"),
            quiet(),
        ),
        (
            "whole-rejoined-in-body",
            whole.to_string(),
            format!(
                "{}{whole}{call}",
                body("exports = module.exports;\n  exports.zapit = void 0;")
            ),
            told(),
        ),
        (
            "whole-chained",
            chained.to_string(),
            format!("{off}{chained}{call}"),
            told(),
        ),
        // told today by what is not read
        (
            "handed",
            real.to_string(),
            format!("function off(e) {{\n  e.zapit = void 0;\n}}\n{real}off(exports);\n"),
            open(),
        ),
        (
            "handed-module",
            real.to_string(),
            format!("function off(e) {{\n  e.zapit = void 0;\n}}\n{real}off(module.exports);\n"),
            open(),
        ),
        (
            "delete",
            real.to_string(),
            format!("{}{real}{call}", body("delete exports.zapit;")),
            open(),
        ),
        (
            "empty",
            real.to_string(),
            format!("{}{real}{call}", body("module.exports = {};")),
            open(),
        ),
    ] {
        cases.push((label, vec![m(&base), user], vec![m(&head)], want));
    }
    cases.push((
        "above-unused",
        vec![m(real)],
        vec![m(&format!("{off}{real}{call}"))],
        told(),
    ));
    cases.push((
        "whole-void-unused",
        vec![m(whole)],
        vec![m(&format!("{off_whole}{whole}{call}"))],
        told(),
    ));
    quiet_when_marked(
        &mut cases,
        &[
            "fewer",
            "never-a-value",
            "whole-bare",
            "whole-rejoined-above",
        ],
    );
    run("deferred", &cases);
}

/// The value of a field runs with "new", wherever the class stands; what is static, and a computed key, run with the
/// class.
#[test]
fn a_field_of_a_class_runs_when_an_object_is_made() {
    let f = "function zapit() {\n  return 1;\n}\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let real = "exports.zapit = zapit;\n";
    let class = |member: &str| format!("class K {{\n  {member}\n}}\n");
    let field = class("x = (exports.zapit = void 0);");
    let private = class("#x = (exports.zapit = void 0);");
    let fixed = class("static x = (exports.zapit = void 0);");
    let block = class("static {\n    exports.zapit = void 0;\n  }");
    let key = class("[(exports.zapit = void 0, \"x\")] = 1;");
    let method_key = class("[(exports.zapit = void 0, \"x\")]() {}");
    let told = || Want(1, "unknown", &["src/m.js", "not known", "zapit"]);
    let quiet = || Want(0, "none", &[]);
    let mut cases: Vec<Case> = Vec::new();
    for (label, head, want) in [
        ("above", format!("{field}{real}new K();\n"), told()),
        ("below", format!("{real}{field}new K();\n"), told()),
        ("private", format!("{private}{real}new K();\n"), told()),
        // made above the real value: nothing is lost, a limit
        ("new-above", format!("{field}new K();\n{real}"), told()),
        (
            "new-on-the-spot-above",
            format!("new ({})();\n{real}", field.trim_end()),
            told(),
        ),
        (
            "new-on-the-spot-below",
            format!("{real}new ({})();\n", field.trim_end()),
            told(),
        ),
        (
            "on-the-spot",
            format!(
                "(function () {{\n{field}  globalThis.k = () => new K();\n}})();\n{real}globalThis.k();\n"
            ),
            told(),
        ),
        ("static-above", format!("{fixed}{real}"), quiet()),
        ("static-below", format!("{real}{fixed}"), told()),
        ("block-above", format!("{block}{real}"), quiet()),
        ("block-below", format!("{real}{block}"), told()),
        ("key-above", format!("{key}{real}"), quiet()),
        ("key-below", format!("{real}{key}"), told()),
        ("method-key-above", format!("{method_key}{real}"), quiet()),
        ("method-key-below", format!("{real}{method_key}"), told()),
        (
            "static-method-key-above",
            format!(
                "{}{real}",
                class("static [(exports.zapit = void 0, \"x\")]() {}")
            ),
            quiet(),
        ),
        (
            "getter-key-above",
            format!(
                "{}{real}",
                class("get [(exports.zapit = void 0, \"x\")]() {\n    return 1;\n  }")
            ),
            quiet(),
        ),
        (
            "object-key-above",
            format!("const o = {{\n  [(exports.zapit = void 0, \"x\")]() {{}},\n}};\n{real}"),
            quiet(),
        ),
        (
            "method-key-in-a-body",
            format!("function off() {{\n{method_key}}}\n{real}off();\n"),
            told(),
        ),
        (
            "static-in-a-field",
            format!(
                "{}{real}new K();\n",
                class("x = class {\n    static y = (exports.zapit = void 0);\n  };")
            ),
            told(),
        ),
    ] {
        cases.push((label, vec![m(real), user], vec![m(&head)], want));
    }
    cases.push((
        "moves",
        vec![m(&format!("{field}{real}")), user],
        vec![m(&format!("{real}{field}"))],
        quiet(),
    ));
    quiet_when_marked(
        &mut cases,
        &[
            "static-above",
            "block-above",
            "key-above",
            "method-key-above",
            "static-method-key-above",
            "getter-key-above",
            "object-key-above",
        ],
    );
    run("field", &cases);
}

/// What an object that is not read gives is not known: "= void 0" after it may take a name back.
#[test]
fn a_name_may_be_taken_out_of_an_object_that_is_not_read() {
    let f = "function zapit() {\n  return 1;\n}\nfunction make() {\n  return { zapit };\n}\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let void = "module.exports.zapit = void 0;\n";
    let real = "module.exports.zapit = zapit;\n";
    let on = |body: &str| format!("if (globalThis.a) {{\n{body}}}\n");
    let off = format!("function off() {{\n  {void}}}\n");
    let more = "module.exports.other = 1;\n";
    let told = || Want(1, "unknown", &["src/m.js", "not known", "zapit"]);
    let quiet = || Want(0, "none", &[]);
    let gone = || {
        Want(
            1,
            "exportedSymbols",
            &["src/m.js:zapit", "no longer in module.exports"],
        )
    };
    let mut cases: Vec<Case> = Vec::new();
    for (form, whole) in [
        ("call", "module.exports = make();\n"),
        ("spread", "module.exports = { ...make() };\n"),
        ("assign", "module.exports = Object.assign({}, make());\n"),
        ("variable", "const all = make();\nmodule.exports = all;\n"),
        ("joined", "module.exports = exports = { zapit };\n"),
    ] {
        let (iff, top) = (format!("{whole}{}", on(void)), format!("{whole}{void}"));
        for (label, base, head, want) in [
            ("if", whole.to_string(), iff.clone(), told()),
            (
                "top",
                whole.to_string(),
                top.clone(),
                // the keys of what make() returns are read
                if matches!(form, "call" | "variable") {
                    gone()
                } else {
                    told()
                },
            ),
            (
                "body",
                whole.to_string(),
                format!("{off}{whole}off();\n"),
                told(),
            ),
            (
                "real-after",
                whole.to_string(),
                format!("{top}{real}"),
                quiet(),
            ),
            (
                "void-first",
                whole.to_string(),
                format!("{void}{whole}"),
                quiet(),
            ),
            ("equal-if", iff.clone(), format!("{iff}{more}"), quiet()),
            ("equal-top", top.clone(), format!("{top}{more}"), quiet()),
            (
                "equal-body",
                format!("{off}{whole}"),
                format!("{off}{whole}{more}"),
                quiet(),
            ),
        ] {
            cases.push((
                leak(format!("{form}-{label}")),
                vec![m(&base), user],
                vec![m(&head)],
                want,
            ));
        }
    }
    let whole = "module.exports = make();\n";
    cases.push((
        "unused",
        vec![m(whole)],
        vec![m(&format!("{whole}{void}"))],
        gone(),
    ));
    let filled = "Object.assign(exports, make());\n";
    let bare = "exports.zapit = void 0;\n";
    for (label, head, want) in [
        ("filled-if", format!("{filled}{}", on(bare)), told()),
        ("filled-top", format!("{filled}{bare}"), told()),
        ("filled-void-first", format!("{bare}{filled}"), quiet()),
    ] {
        cases.push((label, vec![m(filled), user], vec![m(&head)], want));
    }
    cases.push((
        "chain",
        vec![m(whole), user],
        vec![m(&format!(
            "{whole}{}",
            on("module.exports.zapit = module.exports.other = void 0;\n")
        ))],
        Want(1, "unknown", &["src/m.js", "not known", "zapit", "other"]),
    ));
    // the object never had the name: a limit
    cases.push((
        "never-had",
        vec![m(whole)],
        vec![m(&format!("{whole}module.exports.cache = void 0;\n"))],
        Want(1, "unknown", &["src/m.js", "not known", "cache"]),
    ));
    // a limit, nothing is lost: exports is another object by then
    let bare_if = on(bare);
    let open = || Want(1, "unknown", &["src/m.js", "not known"]);
    for (label, mark) in [("bare", ""), ("bare-marked", MARK)] {
        cases.push((
            label,
            vec![m(&format!("{mark}{whole}")), user],
            vec![m(&format!("{mark}{whole}{bare_if}"))],
            open(),
        ));
    }
    // it is the same one where a function further down joins the two
    let join = "function join() {\n  exports = module.exports;\n}\n";
    for (label, whole) in [
        ("join-below-literal", "module.exports = { zapit };\n"),
        ("join-below-call", whole),
    ] {
        cases.push((
            label,
            vec![m(&format!("{MARK}{whole}join();\n{join}")), user],
            vec![m(&format!("{MARK}{whole}join();\n{bare_if}{join}"))],
            open(),
        ));
    }
    run("unread", &cases);
}

/// What TypeScript writes beside its exports gives no name in secret: a new name without a value is no loss.
#[test]
fn a_new_name_in_emitted_text_is_no_loss() {
    let mark = "Object.defineProperty(exports, \"__esModule\", { value: true });\n";
    let star = "__exportStar(require(\"./k\"), exports);\n";
    let one = "exports.one = 1;\n";
    let reset = "function reset() {\n  exports.cache = cache = undefined;\n}\n";
    let plain = format!("{mark}exports.one = void 0;\n{one}");
    let unset = format!("{mark}exports.cache = exports.one = void 0;\nlet cache;\n{one}");
    let set = format!("{mark}exports.cache = exports.one = void 0;\n{one}exports.cache = 2;\n");
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head) in [
        ("unset", plain.clone(), unset.clone()),
        ("set", plain.clone(), set.clone()),
        ("reset", plain.clone(), format!("{unset}{reset}")),
        ("umd-unset", umd(&plain), umd(&unset)),
        ("umd-set", umd(&plain), umd(&set)),
        ("umd-reset", umd(&plain), umd(&format!("{unset}{reset}"))),
        (
            "star-unset",
            format!("{mark}exports.one = void 0;\n{star}{one}"),
            format!("{mark}exports.cache = exports.one = void 0;\n{star}let cache;\n{one}"),
        ),
        (
            "umd-star-set",
            umd(&format!("{mark}exports.one = void 0;\n{star}{one}")),
            umd(&format!(
                "{mark}exports.cache = exports.one = void 0;\n{star}{one}exports.cache = 2;\n"
            )),
        ),
    ] {
        cases.push((
            label,
            vec![("src/k.js", "exports.k = 1;\n"), ("src/m.js", leak(base))],
            vec![("src/m.js", leak(head))],
            Want(0, "none", &[]),
        ));
    }
    // a star may have given the name before: a limit
    let starred = format!("{mark}exports.one = void 0;\n{star}{one}");
    let set_in = "function set() {\n  exports.cache = cache = 2;\n}\n";
    let with = |more: &str| {
        format!("{mark}exports.cache = exports.one = void 0;\n{star}let cache;\n{one}{more}")
    };
    let without = |more: &str| {
        format!(
            "{mark}exports.cache = exports.one = void 0;\nlet cache = 1;\n{one}exports.cache = cache;\n{more}"
        )
    };
    for (label, base, head) in [
        ("star-reset", starred.clone(), with(reset)),
        ("star-set-reset", starred, with(&format!("{set_in}{reset}"))),
        (
            "star-reset-is-new",
            with(set_in),
            with(&format!("{set_in}{reset}")),
        ),
        ("reset-is-new", without(""), without(reset)),
    ] {
        cases.push((
            label,
            vec![("src/k.js", "exports.k = 1;\n"), ("src/m.js", leak(base))],
            vec![("src/m.js", leak(head))],
            Want(1, "unknown", &["src/m.js", "not known", "cache"]),
        ));
    }
    // a factory that returns something may give any name
    let wrap = |factory: &str| {
        leak(format!(
            "(function (factory) {{\n  if (typeof module === \"object\" && typeof module.exports === \"object\") {{\n    var v = factory(require, exports);\n    if (v !== undefined) module.exports = v;\n  }}\n}})({factory});\n"
        ))
    };
    let returns = |more: &str| {
        wrap(&format!(
            "function (require, exports) {{\n  exports.one = 1;\n{more}  return globalThis.make();\n}}"
        ))
    };
    let arrow = |more: &str| {
        wrap(&format!(
            "(require, exports) => (exports.one = 1, {more}globalThis.make())"
        ))
    };
    for (label, base, head) in [
        (
            "factory-returns",
            returns(""),
            returns("  function off() {\n    exports.cache = void 0;\n  }\n"),
        ),
        (
            "factory-arrow",
            arrow(""),
            arrow("globalThis.off = () => { exports.cache = void 0; }, "),
        ),
    ] {
        cases.push((
            label,
            vec![("src/m.js", base)],
            vec![("src/m.js", head)],
            Want(1, "unknown", &["src/m.js", "not known", "cache"]),
        ));
    }
    run("emitted", &cases);
}

/// exports and module.exports are one object until one of them is set to another, and again when they are joined.
#[test]
fn exports_counts_as_long_as_it_is_the_object_users_get() {
    let f = "function zapit() {\n  return 1;\n}\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let void = "exports.zapit = void 0;\n";
    let joined = "module.exports = exports = { zapit };\n";
    let chained = "exports = module.exports = { zapit };\n";
    let whole = "module.exports = { zapit };\n";
    let rejoin = "exports = module.exports;\n";
    let on = |body: &str| format!("if (globalThis.a) {{\n{body}}}\n");
    let after = format!(
        "module.exports = {{}};\n{}exports.zapit = zapit;\n",
        on(rejoin)
    );
    let off = format!("function off() {{\n  {void}}}\n");
    let told = || Want(1, "unknown", &["src/m.js", "not known", "zapit"]);
    let lost = || Want(1, "exportedSymbols", &["src/m.js:zapit"]);
    let quiet = || Want(0, "none", &[]);
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        (
            "joined-if",
            joined.to_string(),
            format!("{joined}{}", on(void)),
            told(),
        ),
        (
            "joined-top",
            joined.to_string(),
            format!("{joined}{void}"),
            told(),
        ),
        (
            "joined-body",
            joined.to_string(),
            format!("{off}{joined}off();\n"),
            told(),
        ),
        (
            "chained-top",
            chained.to_string(),
            format!("{chained}{void}"),
            lost(),
        ),
        (
            "rejoined-top",
            format!("{whole}{rejoin}"),
            format!("{whole}{rejoin}{void}"),
            lost(),
        ),
        (
            "alone-top",
            whole.to_string(),
            format!("{whole}{void}"),
            quiet(),
        ),
        (
            "rejoined-real",
            whole.to_string(),
            format!("module.exports = {{}};\n{rejoin}exports.zapit = zapit;\n"),
            quiet(),
        ),
        // joined on a condition: void 0 may count, a value is not certain
        (
            "maybe-top",
            format!("{whole}{}", on(rejoin)),
            format!("{whole}{}{void}", on(rejoin)),
            told(),
        ),
        (
            "join-goes-on-condition",
            format!("module.exports = {{}};\n{rejoin}exports.zapit = zapit;\n"),
            format!(
                "module.exports = {{}};\n{}exports.zapit = zapit;\n",
                on(rejoin)
            ),
            told(),
        ),
        (
            "maybe-real",
            whole.to_string(),
            format!(
                "module.exports = {{}};\n{}exports.zapit = zapit;\n",
                on(rejoin)
            ),
            told(),
        ),
        // a value after such a join is one on a condition
        (
            "maybe-value-if",
            after.clone(),
            format!("{after}{}", on(void)),
            told(),
        ),
        (
            "maybe-value-top",
            after.clone(),
            format!("{after}{void}"),
            told(),
        ),
        (
            "maybe-value-goes",
            after.clone(),
            format!("module.exports = {{}};\n{}", on(rejoin)),
            told(),
        ),
        (
            "maybe-value-other",
            after.clone(),
            format!("{after}exports.other = 1;\n"),
            quiet(),
        ),
        // the value comes again and nothing is lost: a limit
        (
            "maybe-void-then-real",
            format!("{whole}{}", on(rejoin)),
            format!("{whole}{}{void}exports.zapit = zapit;\n", on(rejoin)),
            told(),
        ),
    ] {
        cases.push((label, vec![m(&base), user], vec![m(&head)], want));
    }
    run("one", &cases);
}

/// A function that returns nothing gives nothing through its variable, as long as nothing else is put into that.
#[test]
fn a_variable_that_is_set_again_may_give_any_name() {
    let f = "function zapit() {\n  return 1;\n}\nfunction make() {\n  return { zapit };\n}\n";
    let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let out = "module.exports = v;\n";
    let void = "if (globalThis.a) {\n  module.exports.zapit = void 0;\n}\n";
    let mut cases: Vec<Case> = Vec::new();
    for (label, v) in [
        ("again", "let v = (function () {})();\nv = { zapit };\n"),
        (
            "on-condition",
            "let v = (function () {})();\nif (!v) {\n  v = { zapit };\n}\n",
        ),
        (
            "in-a-body",
            "let v = (function () {})();\nfunction fill() {\n  v = { zapit };\n}\nfill();\n",
        ),
        (
            "taken-apart",
            "let v = (function () {})();\n[v] = [{ zapit }];\n",
        ),
        (
            "declared-twice",
            "var v = (function () {})();\nvar v = { zapit };\n",
        ),
        // right before, and to stay so
        (
            "returns-on-condition",
            "let v = (function () {\n  if (globalThis.make) {\n    return { zapit };\n  }\n})();\n",
        ),
        (
            "returns-in-try",
            "let v = (function () {\n  try {\n    return { zapit };\n  } catch (e) {}\n})();\n",
        ),
        (
            "returns-object",
            "let v = (function () {\n  return { zapit };\n})();\n",
        ),
        ("named-factory", "let v = make();\n"),
    ] {
        let base = format!("{v}{out}");
        let head = format!("{base}{void}");
        cases.push((
            label,
            vec![m(&base), user],
            vec![m(&head)],
            Want(1, "unknown", &["src/m.js", "not known", "zapit"]),
        ));
    }
    // the form TypeScript writes: a new name without a value is no loss
    let stays = "exports.zapit = zapit;\nlet v = (function () {})();\nif (v !== undefined) {\n  module.exports = v;\n}\n";
    cases.push((
        "stays",
        vec![m(stays), user],
        vec![m(&format!(
            "{stays}function off() {{\n  exports.cache = void 0;\n}}\n"
        ))],
        Want(0, "none", &[]),
    ));
    quiet_when_marked(&mut cases, &["stays"]);
    run("again", &cases);
}

/// The line TypeScript writes into every file it makes from an ES module.
const MARK: &str = "Object.defineProperty(exports, \"__esModule\", { value: true });\n";

/// These cases lose nothing, and only a file with the mark is read finely enough to say so: the row gets a twin with
/// the mark that stays quiet, and is told itself, as the text of an assignment on a condition or in a function changed.
fn quiet_when_marked<'a>(cases: &mut Vec<Case<'a>>, labels: &[&str]) {
    let marked = |files: &[(&'a str, &'a str)]| -> Vec<(&'a str, &'a str)> {
        let with = |f: &(&'a str, &'a str)| -> (&'a str, &'a str) {
            if f.0 == "src/m.js" {
                (f.0, leak(format!("{MARK}{}", f.1)))
            } else {
                *f
            }
        };
        files.iter().map(with).collect()
    };
    for label in labels {
        let case = cases.iter_mut().find(|c| c.0 == *label).unwrap();
        assert_eq!((case.3.0, case.3.1), (0, "none"), "{label}");
        case.3 = Want(1, "unknown", &["src/m.js", "not known"]);
        let twin = (marked(&case.1), marked(&case.2));
        let name = leak(format!("{label}-marked"));
        cases.push((name, twin.0, twin.1, Want(0, "none", &[])));
    }
}

/// A file without the mark of TypeScript: every change of an export on a condition or in a function is told.
#[test]
fn a_hand_written_file_is_compared_by_the_text_of_its_conditions() {
    let f = "function zapit() {\n  return 1;\n}\n";
    let user = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let real = "exports.zapit = zapit;\n";
    let on = |body: &str| format!("if (globalThis.a) {{\n  {body}\n}}\n");
    let off = |body: &str| format!("function off() {{\n  {body}\n}}\n");
    let (one, two) = (on("exports.v = 1;"), on("exports.v = 2;"));
    let both = on("exports.v = 1;\n  exports.w = 1;");
    let comment = "// Object.defineProperty(exports, \"__esModule\", { value: true });\n";
    let string = "const s = 'Object.defineProperty(exports, \"__esModule\", { value: true });';\n";
    let another = "const o = {};\nObject.defineProperty(o, \"__esModule\", { value: true });\n";
    let join = "function join() {\n  exports = module.exports;\n}\n";
    let joined = format!("module.exports = {{}};\njoin();\n{real}{join}");
    let (void, whole) = ("exports.zapit = void 0;\n", "module.exports = { zapit };\n");
    let (void_real, real_void) = (format!("{void}  {real}"), format!("{real}  {void}"));
    let set = |body: &str| format!("function set() {{\n  {body}\n}}\nset();\n");
    let two_bodies = format!("function a() {{\n  {void}}}\nfunction b() {{\n  {real}}}\n");
    let open = || Want(1, "unknown", &["src/m.js", "not known"]);
    let quiet = || Want(0, "none", &[]);
    let lost = || Want(2, "exportedSymbols", &["src/m.js:zapit"]);
    let mut cases: Vec<Case> = Vec::new();
    // label, what stands before the code at base and at head, base, head
    for (label, was, is, base, head, want) in [
        (
            "value",
            "",
            "",
            format!("{real}{one}"),
            format!("{real}{two}"),
            open(),
        ),
        (
            "added",
            "",
            "",
            format!("{real}{one}"),
            format!("{real}{both}"),
            open(),
        ),
        (
            "added-in-a-body",
            "",
            "",
            real.to_string(),
            format!("{real}{}", off("exports.v = 1;")),
            open(),
        ),
        (
            "added-in-umd",
            "",
            "",
            umd(real),
            umd(&format!("{real}exports.v = 1;\n")),
            open(),
        ),
        (
            "value-marked",
            MARK,
            MARK,
            format!("{real}{one}"),
            format!("{real}{two}"),
            quiet(),
        ),
        (
            "added-marked",
            MARK,
            MARK,
            format!("{real}{one}"),
            format!("{real}{both}"),
            quiet(),
        ),
        (
            "added-in-a-body-marked",
            MARK,
            MARK,
            real.to_string(),
            format!("{real}{}", off("exports.v = 1;")),
            quiet(),
        ),
        (
            "mark-goes",
            MARK,
            "",
            format!("{real}{one}"),
            format!("{real}{two}"),
            open(),
        ),
        (
            "mark-comes",
            "",
            MARK,
            format!("{real}{one}"),
            format!("{real}{two}"),
            open(),
        ),
        (
            "mark-in-a-comment",
            comment,
            comment,
            format!("{real}{one}"),
            format!("{real}{two}"),
            open(),
        ),
        (
            "mark-in-a-string",
            string,
            string,
            format!("{real}{one}"),
            format!("{real}{two}"),
            open(),
        ),
        (
            "mark-of-another",
            another,
            another,
            format!("{real}{one}"),
            format!("{real}{two}"),
            open(),
        ),
        // nothing but the mark comes: a call that is not read, and no more than that
        (
            "mark-alone",
            "",
            MARK,
            real.to_string(),
            real.to_string(),
            open(),
        ),
        (
            "mark-alone-goes",
            MARK,
            "",
            real.to_string(),
            real.to_string(),
            open(),
        ),
        // plain statements, layout and what a function does inside are no such change
        (
            "top-added",
            "",
            "",
            format!("{real}{one}"),
            format!("{real}{one}exports.w = 1;\n"),
            quiet(),
        ),
        (
            "top-added-marked",
            MARK,
            MARK,
            real.to_string(),
            format!("{real}exports.w = 1;\n"),
            quiet(),
        ),
        (
            "top-value",
            "",
            "",
            format!("{real}{one}exports.w = 1;\n"),
            format!("{real}{one}exports.w = 2;\n"),
            quiet(),
        ),
        (
            "layout",
            "",
            "",
            format!("{real}{one}"),
            format!("{real}{}", on("// n\n  exports.v  =  1;")),
            quiet(),
        ),
        (
            "inside",
            "",
            "",
            format!("{real}{}", on("exports.v = function () { return 1; };")),
            format!("{real}{}", on("exports.v = function () { return 2; };")),
            quiet(),
        ),
        // a proven loss keeps its level beside such a change, and a name keeps its name
        ("gone", "", "", format!("{real}{one}"), two.clone(), lost()),
        (
            "gone-marked",
            MARK,
            MARK,
            format!("{real}{one}"),
            two.clone(),
            lost(),
        ),
        (
            "blank",
            "",
            "",
            format!("{real}{one}"),
            format!("{real}exports.zapit = void 0;\n{two}"),
            lost(),
        ),
        (
            "no-symbol",
            "",
            "",
            format!("exports.q = 1;\n{real}{one}"),
            format!("{real}{two}"),
            Want(1, "unknown", &["src/m.js", "not known", ": q)"]),
        ),
        // the finer rules still find and name what they found
        (
            "taken-back",
            "",
            "",
            real.to_string(),
            format!("{real}{}", on("exports.zapit = void 0;")),
            Want(1, "unknown", &["src/m.js", "not known", "zapit"]),
        ),
        (
            "taken-back-marked",
            MARK,
            MARK,
            real.to_string(),
            format!("{real}{}", on("exports.zapit = void 0;")),
            Want(1, "unknown", &["src/m.js", "not known", "zapit"]),
        ),
        (
            "join-below-if",
            "",
            "",
            joined.clone(),
            format!("{joined}{}", on("exports.zapit = void 0;")),
            open(),
        ),
        // the order counts: the last one decides, and the texts are the same
        (
            "order-in-a-body",
            "",
            "",
            set(&void_real),
            set(&real_void),
            open(),
        ),
        (
            "order-in-a-body-below",
            "",
            "",
            format!("{real}{}", set(&void_real)),
            format!("{real}{}", set(&real_void)),
            open(),
        ),
        (
            "order-in-one-if",
            "",
            "",
            on(&void_real),
            on(&real_void),
            open(),
        ),
        (
            "order-of-two-ifs",
            "",
            "",
            format!("{}{}", on(void), on(real)),
            format!("{}{}", on(real), on(void)),
            open(),
        ),
        (
            "order-in-one-if-marked",
            MARK,
            MARK,
            on(&void_real),
            on(&real_void),
            open(),
        ),
        (
            "order-of-two-ifs-marked",
            MARK,
            MARK,
            format!("{}{}", on(void), on(real)),
            format!("{}{}", on(real), on(void)),
            open(),
        ),
        (
            "order-with-a-whole",
            "",
            "",
            set(&format!("module.exports.zapit = void 0;\n  {whole}")),
            set(&format!("{whole}  module.exports.zapit = void 0;")),
            open(),
        ),
        // nothing is lost, a limit; the mark knows better
        (
            "order-of-names",
            "",
            "",
            on(&format!("{real}  exports.v = 1;")),
            on(&format!("exports.v = 1;\n  {real}")),
            open(),
        ),
        (
            "order-of-names-marked",
            MARK,
            MARK,
            on(&format!("{real}  exports.v = 1;")),
            on(&format!("exports.v = 1;\n  {real}")),
            quiet(),
        ),
        // what a body sets on exports means nothing any more, and its text stays
        (
            "part-goes-dead",
            "",
            "",
            format!("{real}{}", set("exports[globalThis.k] = 1;")),
            format!("{whole}{}", set("exports[globalThis.k] = 1;")),
            open(),
        ),
        // limits, the value is lost and nothing is said: the order in a body of a marked file, and that of two calls
        (
            "order-in-a-body-marked",
            MARK,
            MARK,
            set(&void_real),
            set(&real_void),
            quiet(),
        ),
        (
            "order-of-calls",
            "",
            "",
            format!("{two_bodies}a();\nb();\n"),
            format!("{two_bodies}b();\na();\n"),
            quiet(),
        ),
        // limits, the value is lost and nothing is said: only the call comes, or a function below joins the two
        (
            "call-comes",
            "",
            "",
            format!("{real}{}", off("exports.zapit = void 0;")),
            format!("{real}{}off();\n", off("exports.zapit = void 0;")),
            quiet(),
        ),
        (
            "join-below-top",
            "",
            "",
            joined.clone(),
            format!("{joined}exports.zapit = void 0;\n"),
            quiet(),
        ),
        (
            "join-below-goes",
            "",
            "",
            joined.clone(),
            format!("module.exports = {{}};\njoin();\n{join}"),
            quiet(),
        ),
    ] {
        let m = |mark: &str, t: &str| ("src/m.js", leak(format!("{mark}{f}{t}")));
        cases.push((label, vec![m(was, &base), user], vec![m(is, &head)], want));
    }
    run("hand", &cases);
}

/// A change of an assignment on a condition may add a row, and never lowers what the same loss is without it.
#[test]
fn a_changed_condition_never_lowers_a_loss() {
    let f = "function zapit() {\n  return 1;\n}\n";
    let real = "exports.zapit = zapit;\n";
    let on = |v: i32| format!("if (globalThis.a) {{\n  exports.v = {v};\n}}\n");
    let direct = (
        "src/u.js",
        "import { zapit } from \"./m\";\nexport const n = zapit();\n",
    );
    let through = (
        "src/u.js",
        "import { zapit } from \"./index\";\nexport const n = zapit();\n",
    );
    let barrel = ("src/index.js", "export { zapit } from \"./m\";\n");
    let star = ("src/index.js", "export * from \"./m\";\n");
    let moved = leak(format!("{f}{real}"));
    let mut bad = Vec::new();
    for (label, more, to) in [
        ("gone", vec![direct], None),
        ("gone-barrel", vec![barrel, through], None),
        ("gone-star", vec![star, through], None),
        ("moves", vec![direct], Some(moved)),
        ("moves-barrel", vec![barrel, through], Some(moved)),
        ("moves-star", vec![star, through], Some(moved)),
    ] {
        let mut base = vec![("src/m.js", leak(format!("{f}{real}{}", on(1))))];
        base.extend(more);
        let levels = [1, 2].map(|v| {
            let own = if to.is_some() { "" } else { f };
            let mut head = vec![("src/m.js", leak(format!("{own}{}", on(v))))];
            head.extend(to.map(|t| ("src/n.js", t)));
            blast(&format!("level-{label}-{v}"), &base, &head).0
        });
        println!("LEVEL {label} {levels:?}");
        if levels[0] == 0 || levels[1] < levels[0] {
            bad.push(format!("CASE {label}: {levels:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A name that "export { }" or "export default" gave is gone for certain: what the same file sets on exports beside it
/// does not lower that, unless it may give the name itself.
#[test]
fn an_es_export_that_goes_keeps_its_level_beside_commonjs() {
    let js = "function run() {\n  return 1;\n}\n";
    let ts = "declare const exports: any;\nfunction run(): number {\n  return 1;\n}\n";
    let on = |body: &str| format!("if (typeof exports === \"object\") {{\n  {body}\n}}\n");
    let off = |body: &str| format!("function old() {{\n  {body}\n}}\n");
    let (one, two) = ("exports.z = 1;", "exports.z = 2;");
    let named = "import { x } from \"./m\";\nexport const n = x();\n";
    let default = "import x from \"./m\";\nexport const n = x();\n";
    let through = "import { x } from \"./index\";\nexport const n = x();\n";
    let gone = "export { run as y };\n";
    let more = "Object.assign(exports, globalThis.more);\n";
    let mut cases: Vec<Case> = Vec::new();
    for (ext, f) in [("js", js), ("ts", ts)] {
        let path = |stem: &str| leak(format!("src/{stem}.{ext}"));
        // label, the export at base, its user, a barrel
        for (way, given, user, barrel) in [
            ("alias", "export { run as x };\n", named, None),
            ("default", "export default run;\n", default, None),
            ("two-names", "export { run as x, run as y };\n", named, None),
            (
                "barrel",
                "export { run as x };\n",
                through,
                Some("export { x } from \"./m\";\n"),
            ),
            (
                "star",
                "export { run as x };\n",
                through,
                Some("export * from \"./m\";\n"),
            ),
        ] {
            // label, what stands beside it at base and at head, whether the loss stays certain
            for (beside, was, is, certain) in [
                ("nothing", String::new(), String::new(), true),
                ("comes", String::new(), on(one), true),
                ("changes", on(one), on(two), true),
                ("goes", on(one), String::new(), true),
                ("body-comes", String::new(), off(one), true),
                ("body-changes", off(one), off(two), true),
                ("body-goes", off(one), String::new(), true),
                // not read, but the text shows that it is another name
                ("or-comes", String::new(), on("exports.z ||= 1;"), true),
                (
                    "define-comes",
                    String::new(),
                    on("Object.defineProperty(exports, \"z\", { value: 1 });"),
                    true,
                ),
                // it may give the name, and explains nothing as long as it stays the same
                ("unread-stays", more.to_string(), more.to_string(), true),
                ("unread-comes", String::new(), more.to_string(), false),
                // a limit: the part that comes gives another name, and the one that may give this one stays
                (
                    "unread-stays-define-comes",
                    more.to_string(),
                    format!(
                        "{more}{}",
                        on("Object.defineProperty(exports, \"z\", { value: 1 });")
                    ),
                    false,
                ),
                (
                    "any-comes",
                    String::new(),
                    on("exports[globalThis.k] = run;"),
                    false,
                ),
                (
                    "gives-it",
                    String::new(),
                    on("exports.x = run;\n  exports.default = run;"),
                    false,
                ),
            ] {
                let mut base = vec![
                    (path("m"), leak(format!("{f}{given}{was}"))),
                    (path("u"), user),
                ];
                base.extend(barrel.map(|b| (path("index"), b)));
                let head = vec![(path("m"), leak(format!("{f}{gone}{is}")))];
                let want = if certain {
                    Want(2, "exportedSymbols", &["no longer exported as"])
                } else {
                    Want(
                        1,
                        "unknown",
                        &["under which names it is exported is not known"],
                    )
                };
                cases.push((leak(format!("{ext}-{way}-{beside}")), base, head, want));
            }
        }
    }
    run("beside", &cases);
}

/// A path through a module of a Rust file ends when the module closes or its line goes: the index counts no users of it.
#[test]
fn a_rust_module_that_closes_is_told() {
    let run_fn = "pub fn run() -> i32 {\n    1\n}\n";
    let a = ("src/a.rs", run_fn);
    let inner = |open: &str| {
        format!("{open}mod inner {{\n    pub fn run() -> i32 {{\n        1\n    }}\n}}\n")
    };
    let prelude =
        |open: &str| format!("mod a;\n{open}mod prelude {{\n    pub use crate::a::*;\n}}\n");
    let told = |file, module| Want(1, "unknown", leak_words(&[file, module, "is not known"]));
    let quiet = || Want(0, "none", &[]);
    let lib = "src/lib.rs";
    let mut cases: Vec<Case> = Vec::new();
    // label, the file that changes, its text at base and at head, what is wanted
    for (label, file, base, head, want) in [
        (
            "closes",
            lib,
            "pub mod a;\n".to_string(),
            "mod a;\n".to_string(),
            told(lib, "module a:"),
        ),
        (
            "narrower",
            lib,
            "pub mod a;\n".into(),
            "pub(crate) mod a;\n".into(),
            told(lib, "module a:"),
        ),
        (
            "opens",
            lib,
            "mod a;\n".into(),
            "pub mod a;\n".into(),
            quiet(),
        ),
        (
            "same",
            lib,
            "mod a;\n".into(),
            "// n\n\nmod a;\n".into(),
            quiet(),
        ),
        (
            "goes",
            lib,
            "pub mod a;\n".into(),
            "// n\n".into(),
            told(lib, "is gone while the file"),
        ),
        (
            "private-goes",
            lib,
            "mod a;\n".into(),
            "// n\n".into(),
            told(lib, "is gone while the file"),
        ),
        (
            "star-above",
            lib,
            "pub mod a;\n".into(),
            "mod a;\npub use a::*;\n".into(),
            told(lib, "one level up"),
        ),
        (
            "inline-closes",
            lib,
            inner("pub "),
            inner(""),
            told(lib, "module inner:"),
        ),
        (
            "inline-narrower",
            lib,
            inner("pub "),
            inner("pub(crate) "),
            told(lib, "module inner:"),
        ),
        ("inline-opens", lib, inner(""), inner("pub "), quiet()),
        (
            "inline-body",
            lib,
            inner("pub "),
            inner("pub ").replace("        1", "        2"),
            quiet(),
        ),
        // it holds no item of its own
        (
            "prelude-closes",
            lib,
            prelude("pub "),
            prelude(""),
            told(lib, "module prelude:"),
        ),
        // nothing imports the root of a program, but its own files use the module
        (
            "root-closes",
            "src/main.rs",
            "pub mod a;\nfn main() {}\n".into(),
            "mod a;\nfn main() {}\n".into(),
            quiet(),
        ),
        (
            "bin-closes",
            "src/bin/t.rs",
            "pub mod a;\nfn main() {}\n".into(),
            "mod a;\nfn main() {}\n".into(),
            quiet(),
        ),
        (
            "root-goes",
            "src/main.rs",
            "mod a;\nfn main() {}\n".into(),
            "fn main() {}\n".into(),
            told("src/main.rs", "is gone while the file"),
        ),
    ] {
        let file: &'static str = file;
        let other = if file == "src/bin/t.rs" {
            ("src/bin/a.rs", run_fn)
        } else {
            a
        };
        cases.push((
            label,
            vec![(file, leak(base)), other],
            vec![(file, leak(head))],
            want,
        ));
    }
    // a limit, nothing is lost: the same module file by another way, through a #[path] the index does not follow
    cases.push((
        "again",
        vec![
            (lib, "pub mod a;\npub mod b;\n"),
            a,
            ("src/b.rs", "pub fn other() {}\n"),
        ],
        vec![
            (lib, "pub mod b;\npub use b::a;\n"),
            (
                "src/b.rs",
                "#[path = \"a.rs\"]\npub mod a;\npub fn other() {}\n",
            ),
        ],
        told(lib, "is gone while the file"),
    ));
    // another module of that name
    cases.push((
        "another",
        vec![
            (lib, "pub mod a;\npub mod b;\n"),
            a,
            ("src/b/mod.rs", "pub mod a;\n"),
            ("src/b/a.rs", "pub fn other() {}\n"),
        ],
        vec![(lib, "pub mod b;\npub use b::a;\n")],
        told(lib, "is gone while the file"),
    ));
    // a program names the modules of its root itself: one inside another closes to it
    let body = |open: &str| {
        format!("{open}mod inner {{\n    pub fn run() -> i32 {{\n        1\n    }}\n}}\n")
    };
    let nested = |open: &str| {
        format!(
            "mod outer {{\n{}}}\nfn main() {{\n    outer::inner::run();\n}}\n",
            body(open)
        )
    };
    let direct = |open: &str| format!("{}fn main() {{\n    inner::run();\n}}\n", body(open));
    let main = "src/main.rs";
    for (label, base, head, want) in [
        (
            "nested-closes",
            nested("pub "),
            nested(""),
            told(main, "module outer::inner:"),
        ),
        (
            "nested-self",
            nested("pub "),
            nested("pub(self) "),
            told(main, "module outer::inner:"),
        ),
        (
            "nested-crate-closes",
            nested("pub(crate) "),
            nested(""),
            told(main, "module outer::inner:"),
        ),
        (
            "nested-crate",
            nested("pub "),
            nested("pub(crate) "),
            quiet(),
        ),
        (
            "nested-super",
            nested("pub "),
            nested("pub(super) "),
            quiet(),
        ),
        ("direct-closes", direct("pub "), direct(""), quiet()),
        (
            "direct-crate",
            direct("pub "),
            direct("pub(crate) "),
            quiet(),
        ),
    ] {
        cases.push((
            label,
            vec![(main, leak(base))],
            vec![(main, leak(head))],
            want,
        ));
    }
    // a module of the file goes that only passes names on, and the root gives the same names
    let root = |more: &str| ("src/lib.rs", leak(format!("mod a;\n{more}")));
    let named = "pub mod prelude {\n    pub use crate::a::run;\n}\n";
    let star = "pub mod prelude {\n    pub use crate::a::*;\n}\n";
    for (label, base, head, want) in [
        (
            "prelude-goes",
            format!("pub use a::run;\n{named}"),
            "pub use a::run;\n".to_string(),
            told(lib, "module prelude:"),
        ),
        (
            "prelude-star-goes",
            format!("pub use a::*;\n{star}"),
            "pub use a::*;\n".into(),
            told(lib, "module prelude:"),
        ),
        (
            "prelude-moves",
            format!("pub use a::run;\n{named}"),
            format!("{named}pub use a::run;\n"),
            quiet(),
        ),
    ] {
        cases.push((label, vec![root(&base), a], vec![root(&head)], want));
    }
    // one of two names leaves a module that stays, beside the same names at the root
    let both = (
        "src/a.rs",
        "pub fn run() -> i32 {\n    1\n}\npub fn stop() -> i32 {\n    2\n}\n",
    );
    let beside = |names: &str| {
        root(&format!(
            "pub use a::{{run, stop}};\npub mod prelude {{\n    pub use crate::a::{names};\n}}\n"
        ))
    };
    cases.push((
        "prelude-loses-one",
        vec![beside("{run, stop}"), both],
        vec![beside("run")],
        Want(1, "changedReexports", &["stop", "src/a.rs"]),
    ));
    // a limit, the path through q is gone and nothing is said: p still passes on the same name
    let pair = |q: &str| {
        root(&format!(
            "pub mod p {{\n    pub use crate::a::{{run, stop}};\n}}\npub mod q {{\n    pub use crate::a::{q};\n}}\n"
        ))
    };
    cases.push((
        "one-of-two-modules",
        vec![pair("{run, stop}"), both],
        vec![pair("run")],
        quiet(),
    ));
    run("module", &cases);
}

fn leak_words(words: &[&str]) -> &'static [&'static str] {
    Vec::leak(words.iter().map(|w| leak(w.to_string())).collect())
}

/// A "pub use" holds under its #[cfg]: under another one it may be gone where it was.
#[test]
fn a_rust_reexport_under_another_condition_is_not_known() {
    let lib = "src/lib.rs";
    let a = ("src/a.rs", "pub fn run() -> i32 {\n    1\n}\n");
    let u = |c: &str| leak(format!("mod a;\n{c}pub use a::run;\n"));
    let star = |c: &str| leak(format!("mod a;\n{c}pub use a::*;\n"));
    let within = |c: &str| {
        leak(format!(
            "mod a;\n{c}pub mod p {{\n    pub use crate::a::run;\n}}\n"
        ))
    };
    let (unix, windows) = ("#[cfg(unix)]\n", "#[cfg(windows)]\n");
    let doc = |x: &str| format!("#[cfg_attr(docsrs, doc(cfg(feature = \"{x}\")))]\n");
    let open = || Want(1, "unknown", &["src/lib.rs", "not known"]);
    let quiet = || Want(0, "none", &[]);
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        ("other", u(unix), u(windows), open()),
        (
            "more",
            u(unix),
            u("#[cfg(unix)]\n#[cfg(debug_assertions)]\n"),
            open(),
        ),
        ("same", u(unix), u("// n\n#[cfg( unix )]\n"), quiet()),
        ("goes", u(unix), u(""), quiet()),
        ("comes", u(""), u(unix), open()),
        ("star-other", star(unix), star(windows), open()),
        ("around", within(unix), within(windows), open()),
        ("note", u(&doc("x")), u(&doc("y")), quiet()),
    ] {
        cases.push((label, vec![(lib, base), a], vec![(lib, head)], want));
    }
    run("use-cfg", &cases);
}

/// A Python def that stays in the text gives nothing when a later statement takes its name away.
#[test]
fn a_python_name_is_what_the_whole_module_leaves() {
    let f = "def run():\n    return 1\n";
    let inner = "    def run():\n        return 1\n";
    let user = (
        "u.py",
        "from p.m import run\n\n\ndef go():\n    return run()\n",
    );
    let cache = "def cache(f):\n    return f\n\n\n";
    let lost = || {
        Want(
            2,
            "exportedSymbols",
            &["p/m.py:run", "no longer exported as run"],
        )
    };
    let open = || Want(1, "unknown", &["p/m.py:run", "not known"]);
    // a second def of the name: which of them is the old one is not told, as before
    let shared = || {
        Want(
            1,
            "unknown",
            &["p/m.py:run", "others share its name and changed too"],
        )
    };
    let quiet = || Want(0, "none", &[]);
    let after = |more: &str| format!("{f}\n\n{more}");
    let two = |a: &str, b: &str| format!("import os\n{a}{inner}{b}{inner}");
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        ("del", f.to_string(), after("del run\n"), lost()),
        (
            "del-of-two",
            after("x = 1\n"),
            after("x = 1\ndel x, run\n"),
            lost(),
        ),
        (
            "del-item",
            format!("{f}d = {{1: 2}}\n"),
            format!("{f}d = {{1: 2}}\ndel d[1]\n"),
            quiet(),
        ),
        (
            "del-its-item",
            after(""),
            after("run.d = [1]\ndel run.d[0]\n"),
            quiet(),
        ),
        (
            "del-and-again",
            f.into(),
            format!("{f}del run\n\n\n{f}"),
            shared(),
        ),
        // the module may still give it
        (
            "del-getattr",
            f.into(),
            after("del run\n\n\ndef __getattr__(name):\n    return lambda: 1\n"),
            open(),
        ),
        (
            "del-globals",
            after("G = globals()\n"),
            after("G = globals()\ndel run\n"),
            open(),
        ),
        (
            "del-global-name",
            after("def set():\n    global run\n    run = 1\n"),
            after("def set():\n    global run\n    run = 1\n\n\ndel run\n"),
            open(),
        ),
        (
            "del-on-condition",
            after("import os\n"),
            after("import os\nif os.name:\n    del run\n"),
            open(),
        ),
        (
            "del-in-main",
            f.into(),
            after("if __name__ == \"__main__\":\n    del run\n"),
            quiet(),
        ),
        // another value
        ("none", f.into(), after("run = None\n"), open()),
        (
            "none-stays",
            after("run = None\n"),
            after("run = None\nx = 1\n"),
            quiet(),
        ),
        (
            "none-changes",
            after("run = None\n"),
            after("run = 0\n"),
            open(),
        ),
        (
            "none-in-a-call",
            f.into(),
            after("print(run := None)\n"),
            open(),
        ),
        (
            "compared",
            after("a = 1\n"),
            after("a = 1\nrun = a == str(run)\n"),
            open(),
        ),
        (
            "del-after-none",
            after("run = None\n"),
            after("run = None\ndel run\n"),
            open(),
        ),
        (
            "attribute",
            f.into(),
            after("run.x = 1\nrun = run.x\n"),
            open(),
        ),
        (
            "one-of-two",
            after("a = 1\n"),
            after("a = 1\nrun = None if a else run\n"),
            open(),
        ),
        ("its-result", f.into(), after("run = run()\n"), open()),
        (
            "call-one-of-two",
            format!("{cache}{f}"),
            format!("{cache}{f}run = cache(run) if cache else None\n"),
            open(),
        ),
        // the same function, handed through a call
        (
            "cached",
            format!("{cache}{f}"),
            format!("{cache}{f}run = cache(run)\n"),
            quiet(),
        ),
        (
            "cached-twice",
            format!("import functools\n{f}"),
            format!("import functools\n{f}run = functools.lru_cache(1)(run)\n"),
            quiet(),
        ),
        // the def itself goes under a condition
        (
            "condition",
            format!("import os\n{f}"),
            format!("import os\nif os.name:\n{inner}"),
            open(),
        ),
        (
            "both-branches",
            format!("import os\n{f}"),
            two("if os.name:\n", "else:\n"),
            shared(),
        ),
        (
            "branch-import",
            format!("import os\n{f}"),
            format!("import os\nif os.name:\n{inner}else:\n    from os import getcwd as run\n"),
            quiet(),
        ),
        (
            "try-import",
            format!("import os\n{f}"),
            format!(
                "import os\ntry:\n{inner}except ImportError:\n    from os import getcwd as run\n"
            ),
            quiet(),
        ),
        (
            "one-more-branch",
            format!("import os\n{f}"),
            two("if os.name:\n", "elif os.sep:\n"),
            open(),
        ),
        (
            "try-both",
            format!("import os\n{f}"),
            two("try:\n", "except ImportError:\n"),
            shared(),
        ),
        (
            "try-raises",
            format!("import os\n{f}"),
            format!("import os\ntry:\n{inner}except ImportError:\n    raise\n"),
            quiet(),
        ),
        (
            "try-passes",
            format!("import os\n{f}"),
            format!("import os\ntry:\n{inner}except ImportError:\n    pass\n"),
            open(),
        ),
        (
            "try-none",
            format!("import os\n{f}"),
            format!("import os\ntry:\n{inner}except ImportError:\n    run = None\n"),
            open(),
        ),
        (
            "loop",
            format!("import os\n{f}"),
            format!("import os\nfor _ in os.sep:\n{inner}"),
            open(),
        ),
        // base gives it only on a condition, and head never does
        (
            "condition-then-del",
            format!("import os\nif os.name:\n{inner}"),
            format!("import os\nif os.name:\n{inner}del run\n"),
            open(),
        ),
        (
            "condition-then-none",
            format!("import os\nif os.name:\n{inner}"),
            format!("import os\nif os.name:\n{inner}run = None\n"),
            open(),
        ),
        (
            "loop-then-del",
            format!("import os\nfor _ in os.sep:\n{inner}"),
            format!("import os\nfor _ in os.sep:\n{inner}del run\n"),
            open(),
        ),
        (
            "with-then-del",
            format!("import os\nwith open(os.devnull):\n{inner}"),
            format!("import os\nwith open(os.devnull):\n{inner}del run\n"),
            open(),
        ),
        // a limit, the name is gone and nothing is said: it is not certain on either side
        (
            "condition-turns",
            format!("import os\nif os.name:\n{inner}"),
            format!("import os\nif not os.name:\n{inner}"),
            quiet(),
        ),
        ("again", f.into(), format!("{f}\n\n{f}"), shared()),
        (
            "raise-elsewhere",
            format!("import os\n{f}"),
            format!("import os\nif not os.name:\n    raise ImportError\n{f}"),
            quiet(),
        ),
        // a limit, the name is gone and nothing is said: the word shows no name
        (
            "popped",
            f.into(),
            after("globals().pop(\"run\")\n"),
            quiet(),
        ),
    ] {
        cases.push((
            label,
            vec![("p/__init__.py", ""), ("p/m.py", leak(base)), user],
            vec![("p/m.py", leak(head))],
            want,
        ));
    }
    run("ends", &cases);
}

/// The object a file gives may be written elsewhere in it: in a variable, or in a function that is called there.
#[test]
fn an_object_written_elsewhere_is_read_by_its_keys() {
    let f = "function a() {\n  return 1;\n}\nfunction b() {\n  return 2;\n}\n";
    let user = (
        "src/u.js",
        "const m = require(\"./m\");\nexport const n = m.a() + m.b();\n",
    );
    let out = "module.exports = api;\n";
    let api = |keys: &str| format!("const api = {{ {keys} }};\n");
    let iife =
        |keys: &str| format!("module.exports = (function () {{\n  return {{ {keys} }};\n}})();\n");
    let inner = |keys: &str| {
        format!(
            "module.exports = (function () {{\n  const api = {{ {keys} }};\n  return api;\n}})();\n"
        )
    };
    let make = |keys: &str| {
        format!("function make() {{\n  return {{ {keys} }};\n}}\nmodule.exports = make();\n")
    };
    let arrow =
        |keys: &str| format!("const make = () => ({{ {keys} }});\nmodule.exports = make();\n");
    let factory = |keys: &str| {
        format!(
            "(function (root, factory) {{\n  if (typeof module === \"object\") module.exports = factory();\n  else root.X = factory();\n}})(this, function () {{\n  return {{ {keys} }};\n}});\n"
        )
    };
    let with = |more: &str| format!("{}{more}{out}", api("a"));
    let (set, call) = (
        "function setup() {\n  api.b = b;\n}\nsetup();\n",
        "function setup() {\n}\nsetup();\n",
    );
    let this = "init() { this.b = b; }";
    let named = || {
        Want(
            1,
            "exportedSymbols",
            &["src/m.js:b", "no longer in module.exports"],
        )
    };
    let open = || Want(1, "unknown", &["src/m.js", "not known"]);
    let quiet = || Want(0, "none", &[]);
    let mut cases: Vec<Case> = Vec::new();
    for (label, base, head, want) in [
        ("const", api("a, b") + out, api("a") + out, named()),
        (
            "var",
            format!("var api = {{ a, b }};\n{out}"),
            format!("var api = {{ a }};\n{out}"),
            named(),
        ),
        ("on-the-spot", iife("a, b"), iife("a"), named()),
        ("const-inside", inner("a, b"), inner("a"), named()),
        ("make", make("a, b"), make("a"), named()),
        ("arrow", arrow("a, b"), arrow("a"), named()),
        (
            "umd",
            factory("a, b"),
            factory("a"),
            Want(1, "unknown", &["src/m.js", "b"]),
        ),
        (
            "second-name",
            format!("{}const o = api;\n{out}", api("a, b")),
            format!("{}const o = api;\n{out}", api("a")),
            named(),
        ),
        (
            "frozen",
            format!("{}module.exports = Object.freeze(api);\n", api("a, b")),
            format!("{}module.exports = Object.freeze(api);\n", api("a")),
            named(),
        ),
        (
            "sealed-const",
            format!("const api = Object.seal({{ a, b }});\n{out}"),
            format!("const api = Object.seal({{ a }});\n{out}"),
            named(),
        ),
        // as before: a literal given out so, and one that is frozen now, are compared as text
        (
            "frozen-in-place",
            "module.exports = Object.freeze({ a, b });\n".into(),
            "module.exports = Object.freeze({ a });\n".into(),
            open(),
        ),
        (
            "frozen-now",
            api("a, b") + out,
            format!("{}module.exports = Object.freeze(api);\n", api("a, b")),
            open(),
        ),
        // a key set on it goes
        ("set", with("api.b = b;\n"), with(""), open()),
        ("set-in-a-body", with(set), with(call), open()),
        (
            "set-by-second-name",
            with("const o = api;\no.b = b;\n"),
            with("const o = api;\n"),
            open(),
        ),
        (
            "set-by-a-chain",
            with("const o = api;\nconst p = o;\np.b = b;\n"),
            with("const o = api;\nconst p = o;\n"),
            open(),
        ),
        ("set-by-pattern", with("[api.b] = [b];\n"), with(""), open()),
        (
            "deleted",
            api("a, b") + out,
            format!("{}delete api.b;\n{out}", api("a, b")),
            open(),
        ),
        (
            "set-again",
            format!("let api = {{ a, b }};\napi = {{ a, b }};\n{out}"),
            format!("let api = {{ a, b }};\napi = {{ a }};\n{out}"),
            open(),
        ),
        (
            "set-later",
            format!("let api;\napi = {{ a, b }};\n{out}"),
            format!("let api;\napi = {{ a }};\n{out}"),
            open(),
        ),
        (
            "method-with-this",
            format!("{}api.init();\n{out}", api(&format!("a, {this}"))),
            api(&format!("a, {this}")) + out,
            open(),
        ),
        (
            "module-by-name",
            format!("{}{out}const o = module.exports;\no.b = b;\n", api("a")),
            format!("{}{out}const o = module.exports;\n", api("a")),
            named(),
        ),
        (
            "set-before-the-whole",
            api("a, b") + out,
            format!("{}module.exports.b = b;\n{out}", api("a")),
            named(),
        ),
        // nothing is lost
        ("added", api("a, b") + out, api("a, b, c: 1") + out, quiet()),
        (
            "into-the-spot",
            "module.exports = { a, b };\n".into(),
            "module.exports = (() => ({ a, b }))();\n".into(),
            open(),
        ),
        (
            "out-of-the-spot",
            "module.exports = (() => ({ a, b }))();\n".into(),
            "module.exports = { a, b };\n".into(),
            open(),
        ),
        (
            "on-the-spot-added",
            iife("a, b"),
            iife("a, b, c: 1"),
            quiet(),
        ),
        ("on-the-spot-order", iife("a, b"), iife("b, a"), quiet()),
        (
            "on-the-spot-value",
            iife("a, b, n: 1"),
            iife("a, b, n: 2"),
            quiet(),
        ),
        (
            "arrow-on-the-spot",
            "module.exports = (() => ({ a, b }))();\n".into(),
            "module.exports = (() => ({ a }))();\n".into(),
            named(),
        ),
        (
            "arrow-on-the-spot-added",
            "module.exports = (() => ({ a, b }))();\n".into(),
            "module.exports = (() => ({ a, b, c: 1 }))();\n".into(),
            quiet(),
        ),
        ("umd-added", factory("a, b"), factory("a, b, c: 1"), quiet()),
        (
            "value",
            api("a, b, n: 1") + out,
            api("a, b, n: 2") + out,
            quiet(),
        ),
        (
            "var-value",
            format!("var api = {{ a, b, n: 1 }};\n{out}"),
            format!("var api = {{ a, b, n: 2 }};\n{out}"),
            quiet(),
        ),
        ("order", api("a, b") + out, api("b, a") + out, quiet()),
        (
            "into-a-const",
            "module.exports = { a, b };\n".into(),
            api("a, b") + out,
            quiet(),
        ),
        (
            "out-of-a-const",
            api("a, b") + out,
            "module.exports = { a, b };\n".into(),
            quiet(),
        ),
        (
            "another-const",
            api("a, b") + out,
            "const lib = { a, b };\nmodule.exports = lib;\n".to_string(),
            quiet(),
        ),
        (
            "another-const-less",
            api("a, b") + out,
            "const lib = { a };\nmodule.exports = lib;\n".to_string(),
            named(),
        ),
        (
            "another-const-set",
            api("a, b") + out,
            "const lib = { a, b };\nlib.c = 1;\nmodule.exports = lib;\n".to_string(),
            open(),
        ),
        (
            "comes-as-its-own",
            api("a, b") + out,
            format!("{}{out}module.exports.b = b;\n", api("a")),
            quiet(),
        ),
        (
            "given-twice",
            api("a, b") + out,
            format!("{}{out}module.exports.default = api;\n", api("a, b")),
            quiet(),
        ),
        (
            "read",
            api("a, b") + out,
            format!("{}const x = api.a();\n{out}", api("a, b")),
            quiet(),
        ),
        // limits, b is lost and nothing is said
        (
            "body-of-a-method",
            format!("{}api.init();\n{out}", api(&format!("a, {this}"))),
            format!("{}api.init();\n{out}", api("a, init() { this.c = b; }")),
            quiet(),
        ),
        (
            "body-of-a-function",
            with("function fill(o) {\n  o.b = b;\n}\nfill(api);\n"),
            with("function fill(o) {\n  o.c = b;\n}\nfill(api);\n"),
            quiet(),
        ),
        (
            "class",
            "class X {\n  static a() {}\n  static b() {}\n}\nmodule.exports = X;\n".into(),
            "class X {\n  static a() {}\n}\nmodule.exports = X;\n".into(),
            quiet(),
        ),
        (
            "not-a-literal",
            "const api = load();\napi.b = b;\nmodule.exports = api;\n".into(),
            "const api = load();\nmodule.exports = api;\n".into(),
            quiet(),
        ),
    ] {
        let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
        cases.push((label, vec![m(&base), user], vec![m(&head)], want));
    }
    // "export default" and "export ="
    let ts = "function a(): number {\n  return 1;\n}\nfunction b(): number {\n  return 2;\n}\n";
    for (label, give) in [
        ("ts-default", "export default "),
        ("ts-equals", "export = "),
    ] {
        let m = |t: String| ("src/m.ts", leak(format!("{ts}{t}")));
        let of = |keys: &str| m(format!("const api = {{ {keys} }};\n{give}api;\n"));
        let made = |keys: &str| {
            m(format!(
                "function make() {{\n  return {{ {keys} }};\n}}\n{give}make();\n"
            ))
        };
        let gone = || Want(1, "unknown", &["src/m.ts", "has no key b any more"]);
        let l = |x: &str| leak(format!("{label}-{x}"));
        cases.push((l("const"), vec![of("a, b")], vec![of("a")], gone()));
        cases.push((l("make"), vec![made("a, b")], vec![made("a")], gone()));
        cases.push((
            l("added"),
            vec![of("a, b")],
            vec![of("a, b, c: 1")],
            quiet(),
        ));
        cases.push((
            l("into-a-const"),
            vec![m(format!("{give}{{ a, b }};\n"))],
            vec![of("a, b")],
            quiet(),
        ));
    }
    run("elsewhere", &cases);
}

/// A function that gives the object may return in several places, or only on a condition: every "return" counts.
#[test]
fn every_return_of_a_function_that_gives_the_object_counts() {
    let f = "function a() {\n  return 1;\n}\nfunction b() {\n  return 2;\n}\n";
    let user = (
        "src/u.js",
        "const m = require(\"./m\");\nexport const n = m.a() + m.b();\n",
    );
    // globalThis.k is not set in the outside check: the second object is given
    let two = |x: &str, y: &str| {
        format!("  if (globalThis.k) {{\n    return {{ {x} }};\n  }}\n  return {{ {y} }};\n")
    };
    let under = |x: &str| format!("  if (!globalThis.k) {{\n    return {{ {x} }};\n  }}\n");
    let direct = |x: &str| format!("  return {{ {x} }};\n");
    let either = |x: &str, y: &str| format!("  return globalThis.k ? {{ {x} }} : {{ {y} }};\n");
    let make = |body: &str| format!("function make() {{\n{body}}}\nmodule.exports = make();\n");
    let spot = |body: &str| format!("module.exports = (function (x) {{\n{body}}})(1);\n");
    let wrapped = |body: &str| {
        format!(
            "(function (root, factory) {{\n  if (typeof module === \"object\") module.exports = factory();\n  else root.X = factory();\n}})(this, function () {{\n{body}}});\n"
        )
    };
    let held = |body: &str| {
        format!("function make() {{\n{body}}}\nconst api = make();\nmodule.exports = api;\n")
    };
    let frozen = |body: &str| {
        format!("function make() {{\n{body}}}\nmodule.exports = Object.freeze(make());\n")
    };
    let passed = |body: &str| {
        format!(
            "function make() {{\n{body}}}\nfunction outer() {{\n  return make();\n}}\nmodule.exports = outer();\n"
        )
    };
    let open = || Want(1, "unknown", &["src/m.js", "not known"]);
    let quiet = || Want(0, "none", &[]);
    let (both, less) = (two("a, b", "a, b"), two("a, b", "a"));
    let mut cases: Vec<Case> = Vec::new();
    for (form, of) in [
        ("make", &make as &dyn Fn(&str) -> String),
        ("spot", &spot),
        ("umd", &wrapped),
        ("held", &held),
        ("frozen", &frozen),
        ("passed", &passed),
    ] {
        for (label, base, head, want) in [
            ("one-loses", both.clone(), less.clone(), open()),
            ("only-one-loses", under("a, b"), under("a"), open()),
            (
                "either-loses",
                either("a, b", "a, b"),
                either("a, b", "a"),
                open(),
            ),
            ("same", both.clone(), format!("  // n\n{both}"), quiet()),
            (
                "value",
                two("a, b, n: 1", "a, b, n: 1"),
                two("a, b, n: 1", "a, b, n: 2"),
                quiet(),
            ),
        ] {
            let m = |body: &str| ("src/m.js", leak(format!("{f}{}", of(body))));
            let label = leak(format!("{form}-{label}"));
            cases.push((label, vec![m(&base), user], vec![m(&head)], want));
        }
    }
    let shared = |x: &str| {
        format!(
            "  const r = {{ {x} }};\n  if (globalThis.k) {{\n    return r;\n  }}\n  return r;\n"
        )
    };
    let nested = |x: &str| format!("  function h() {{\n    return {{ {x} }};\n  }}\n{both}");
    let load = |n: i32| {
        make(&format!(
            "  if (globalThis.k) {{\n    return load(1);\n  }}\n  return load({n});\n"
        )) + "function load(n) {\n  return { a, b };\n}\n"
    };
    let inner = |x: &str| {
        make("  if (globalThis.k) {\n    return { a, b };\n  }\n  return other();\n")
            + &format!("function other() {{\n  return {{ {x} }};\n}}\n")
    };
    let variable = |x: &str| {
        format!("const api = globalThis.k ? {{ a, b }} : {{ {x} }};\nmodule.exports = api;\n")
    };
    let emitted = |n: i32| {
        umd(&format!(
            "exports.a = a;\nexports.b = b;\nexports.c = function () {{ return {n}; }};\n"
        ))
    };
    for (label, base, head, want) in [
        ("first-loses", make(&both), make(&two("a", "a, b")), open()),
        // the same two, the other way round
        (
            "swapped",
            make(&two("a", "a, b")),
            make(&two("a, b", "a")),
            open(),
        ),
        (
            "shared-loses",
            make(&shared("a, b")),
            make(&shared("a")),
            open(),
        ),
        (
            "or-loses",
            make("  return globalThis.k || { a, b };\n"),
            make("  return globalThis.k || { a };\n"),
            open(),
        ),
        ("variable-loses", variable("a, b"), variable("a"), open()),
        (
            "goes-under-if",
            make(&direct("a, b")),
            make(&under("a, b")),
            open(),
        ),
        (
            "return-goes",
            make(&both),
            make("  if (globalThis.k) {\n    return { a, b };\n  }\n"),
            open(),
        ),
        (
            "bare-comes",
            make(&direct("a, b")),
            make(&format!(
                "  if (!globalThis.k) {{\n    return;\n  }}\n{}",
                direct("a, b")
            )),
            open(),
        ),
        (
            "marked",
            format!("{MARK}{}", make(&both)),
            format!("{MARK}{}", make(&less)),
            open(),
        ),
        // the text of the call counts as before
        (
            "parameter",
            spot(&both),
            spot(&both).replace("(x)", "(y)"),
            open(),
        ),
        (
            "other-name",
            held(&both),
            held(&both).replace("api", "lib"),
            open(),
        ),
        (
            "body",
            make(&both),
            make(&format!("  const x = 1;\n{both}")),
            quiet(),
        ),
        ("nested", make(&nested("a")), make(&nested("b")), quiet()),
        ("no-literal", load(2), load(3), quiet()),
        ("emitted", emitted(1), emitted(2), quiet()),
        // a limit, nothing is lost
        (
            "added",
            make(&both),
            make(&two("a, b", "a, b, c: 1")),
            open(),
        ),
        // limits, b is lost and nothing is said: the condition, and a call that one of the returns makes
        (
            "condition-turns",
            make(&two("a", "a, b")),
            make(&two("a", "a, b")).replace("(globalThis.k)", "(!globalThis.k)"),
            quiet(),
        ),
        ("call-in-a-return", inner("a, b"), inner("a"), quiet()),
    ] {
        let m = |t: &str| ("src/m.js", leak(format!("{f}{t}")));
        cases.push((label, vec![m(&base), user], vec![m(&head)], want));
    }
    // a name that is lost without them stays lost
    let own = |t: String| {
        (
            "src/m.js",
            leak(format!("{f}function z() {{\n  return 3;\n}}\n{t}")),
        )
    };
    cases.push((
        "level",
        vec![
            own(format!("{}module.exports.z = z;\n", make(&both))),
            (
                "src/u.js",
                "import { z } from \"./m\";\nexport const n = z();\n",
            ),
        ],
        vec![own(make(&less))],
        // it is a WATCH without them, too
        Want(1, "unknown", &["src/m.js", "not known", ": z)"]),
    ));
    cases.push((
        "level-es",
        vec![
            own(format!("{}export {{ z as x }};\n", make(&both))),
            (
                "src/u.js",
                "import { x } from \"./m\";\nexport const n = x();\n",
            ),
        ],
        vec![own(format!("{}export {{ z as y }};\n", make(&less)))],
        Want(
            2,
            "exportedSymbols",
            &["src/m.js:z", "no longer exported as x"],
        ),
    ));
    let ts = "function a(): number {\n  return 1;\n}\nfunction b(): number {\n  return 2;\n}\ndeclare const k: boolean;\n";
    for (label, give, import) in [
        ("ts-default", "export default ", "import m from \"./m\";\n"),
        ("ts-equals", "export = ", "import m = require(\"./m\");\n"),
    ] {
        let user = (
            "src/u.ts",
            leak(format!("{import}export const n: number = m.a() + m.b();\n")),
        );
        let of = |body: &str| {
            let body = body.replace("globalThis.k", "k");
            (
                "src/m.ts",
                leak(format!("{ts}function make() {{\n{body}}}\n{give}make();\n")),
            )
        };
        let gone = || {
            Want(
                1,
                "unknown",
                &["src/m.ts", "cannot be read as a list of keys"],
            )
        };
        let l = |x: &str| leak(format!("{label}-{x}"));
        for (x, base, head, want) in [
            ("one-loses", both.clone(), less.clone(), gone()),
            (
                "either-loses",
                either("a, b", "a, b"),
                either("a, b", "a"),
                gone(),
            ),
            ("second-comes", direct("a, b"), two("a", "a, b"), gone()),
            (
                "value",
                two("a, b, n: 1", "a, b, n: 1"),
                two("a, b, n: 1", "a, b, n: 2"),
                quiet(),
            ),
        ] {
            cases.push((l(x), vec![of(&base), user], vec![of(&head)], want));
        }
    }
    // the condition stands in "export default" itself
    for (label, path, f, k, user) in [
        (
            "js-direct",
            "src/m.js",
            f,
            "globalThis.k",
            (
                "src/u.js",
                "import m from \"./m\";\nexport const n = m.a() + m.b();\n",
            ),
        ),
        (
            "ts-direct",
            "src/m.ts",
            ts,
            "k",
            (
                "src/u.ts",
                "import m from \"./m\";\nexport const n: number = m.a() + m.b();\n",
            ),
        ),
    ] {
        let of = |x: &str, y: &str| {
            (
                path,
                leak(format!("{f}export default {k} ? {{ {x} }} : {{ {y} }};\n")),
            )
        };
        let gone = Want(
            1,
            "unknown",
            leak_words(&[path, "cannot be read as a list of keys"]),
        );
        let l = |x: &str| leak(format!("{label}-{x}"));
        cases.push((
            l("loses"),
            vec![of("a, b", "a, b"), user],
            vec![of("a, b", "a")],
            gone,
        ));
        cases.push((
            l("value"),
            vec![of("a, b, n: 1", "a, b, n: 1"), user],
            vec![of("a, b, n: 1", "a, b, n: 2")],
            quiet(),
        ));
    }
    run("returns", &cases);
}
