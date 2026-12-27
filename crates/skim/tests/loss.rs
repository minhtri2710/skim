//! What blast and review say a change lost, moved or left unclear: exported symbols, re-exports, entry points and
//! effects, over synthetic git changes in TypeScript, Python, Go, Rust and Java.

mod support;

use std::path::Path;

use serde_json::Value;
use skim::tmpdir::TmpDir;
use support::{Fixture, skim, write_file};

type Files<'a> = &'a [(&'a str, &'a str)];

fn git(root: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository with base committed and head in the working tree; a file with the text "-" is deleted.
fn repo(label: &str, base: Files, head: Files) -> TmpDir {
    let root = TmpDir::canonical(label);
    write_file(&root, ".gitignore", ".skim/\n");
    write_file(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"target\":\"es2022\",\"module\":\"esnext\",\"moduleResolution\":\"bundler\"}}\n",
    );
    write_file(
        &root,
        "package.json",
        "{\"name\":\"lib\",\"version\":\"1.0.0\",\"dependencies\":{\"express\":\"4\"}}\n",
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

struct Seen {
    code: i32,
    data: Value,
}

fn blast(label: &str, base: Files, head: Files) -> Seen {
    let root = repo(label, base, head);
    let r = skim(&root, &["blast", "--base", "HEAD", "--json"]);
    assert!(
        (0..3).contains(&r.code),
        "{label}: {}{}",
        r.stdout,
        r.stderr
    );
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    Seen {
        code: r.code,
        data: v["data"].clone(),
    }
}

impl Seen {
    /// "LEVEL change: reasons" of a changed symbol, or "" when it is not listed.
    fn symbol(&self, target: &str) -> String {
        let rows: Vec<String> = self.data["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["target"] == target)
            .map(|s| {
                format!(
                    "{} {}: {}",
                    s["classification"].as_str().unwrap(),
                    s["change"].as_str().unwrap(),
                    texts(&s["reasons"]).join("; ")
                )
            })
            .collect();
        rows.join(" | ")
    }

    fn lost(&self) -> &Value {
        &self.data["lost"]
    }

    /// The targets of the lost exported symbols, sorted.
    fn exports(&self) -> Vec<String> {
        column(&self.lost()["exportedSymbols"], "target")
    }

    fn unknown(&self) -> String {
        self.lost()["unknown"].to_string()
    }

    fn nothing_lost(&self) -> bool {
        ["exportedSymbols", "reexports", "entryPoints", "effects"]
            .iter()
            .all(|k| self.lost()[*k].as_array().is_some_and(Vec::is_empty))
    }
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().map(|x| x.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

fn column(v: &Value, key: &str) -> Vec<String> {
    let mut out: Vec<String> = v
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| x[key].as_str().unwrap_or("?").to_string())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

const M: &str = "export function m(a: number): number {\n  const b = a * 7;\n  return b + 4;\n}\n";
const K: &str = "export const k = 1;\n";
const CARGO: (&str, &str) = (
    "Cargo.toml",
    "[package]\nname = \"r\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
);
const GOMOD: (&str, &str) = ("go.mod", "module ex.com/g\n\ngo 1.22\n");
const GO_M: &str = "func M(a int) int {\n\tb := a * 7\n\treturn b + 4\n}\n";

#[test]
fn an_exported_symbol_that_goes_without_a_known_user_is_watch() {
    // file, base text, head text, target
    let cases = [
        (
            "ts",
            "src/a.ts",
            format!("{K}{M}"),
            K.to_string(),
            "src/a.ts:m",
        ),
        (
            "py",
            "pkg/a.py",
            "K = 1\n\ndef m(a):\n    return a + 4\n".into(),
            "K = 1\n".into(),
            "pkg/a.py:m",
        ),
        (
            "go",
            "a.go",
            format!("package g\n\nfunc K() int {{ return 1 }}\n\n{GO_M}"),
            "package g\n\nfunc K() int { return 1 }\n".into(),
            "a.go:M",
        ),
        (
            "rs",
            "src/lib.rs",
            "pub fn k() -> i32 { 1 }\npub fn m(a: i32) -> i32 { a + 4 }\n".into(),
            "pub fn k() -> i32 { 1 }\n".into(),
            "src/lib.rs:m",
        ),
    ];
    for (name, file, base, head, target) in &cases {
        let s = blast(
            &format!("loss-gone-{name}"),
            &[CARGO, GOMOD, (file, base)],
            &[(file, head)],
        );
        let row = s.symbol(target);
        assert!(row.starts_with("WATCH removed: "), "{name}: {row}");
        assert!(
            row.contains("no user found in this repository"),
            "{name}: {row}"
        );
        assert!(row.contains("not known"), "{name}: {row}");
        assert_eq!(s.code, 1, "{name}");
        assert_eq!(s.exports(), [*target], "{name}: {}", s.lost());
    }
}

#[test]
fn an_unexported_symbol_and_a_changed_signature_are_watch() {
    let cases = [
        (
            "ts-hidden",
            "src/a.ts",
            M.to_string(),
            M.replace("export ", ""),
            "src/a.ts:m",
            true,
        ),
        (
            "rs-hidden",
            "src/lib.rs",
            "pub fn m(a: i32) -> i32 { a + 4 }\n".into(),
            "fn m(a: i32) -> i32 { a + 4 }\n".into(),
            "src/lib.rs:m",
            true,
        ),
        (
            "ts-sig",
            "src/a.ts",
            M.to_string(),
            M.replace("a: number)", "a: number, c: number)"),
            "src/a.ts:m",
            false,
        ),
        (
            "py-sig",
            "pkg/a.py",
            "def m(a):\n    return a\n".into(),
            "def m(a, c):\n    return a\n".into(),
            "pkg/a.py:m",
            false,
        ),
        (
            "go-sig",
            "a.go",
            format!("package g\n\n{GO_M}"),
            format!("package g\n\n{}", GO_M.replace("a int)", "a int, c int)")),
            "a.go:M",
            false,
        ),
        (
            "rs-sig",
            "src/lib.rs",
            "pub fn m(a: i32) -> i32 { a + 4 }\n".into(),
            "pub fn m(a: i32, c: i32) -> i32 { a + 4 }\n".into(),
            "src/lib.rs:m",
            false,
        ),
    ];
    for (name, file, base, head, target, lost) in &cases {
        let s = blast(
            &format!("loss-{name}"),
            &[CARGO, GOMOD, (file, base)],
            &[(file, head)],
        );
        let row = s.symbol(target);
        assert!(row.starts_with("WATCH modified: "), "{name}: {row}");
        assert!(
            row.contains("no user found in this repository"),
            "{name}: {row}"
        );
        assert_eq!(s.code, 1, "{name}");
        // a changed signature is a changed symbol, not a lost one
        assert_eq!(!s.exports().is_empty(), *lost, "{name}: {}", s.lost());
    }
}

#[test]
fn reasons_say_only_what_is_known() {
    let user = "import { m } from \"./a\";\nexport function u(): number {\n  return m(1);\n}\n";
    let s = blast(
        "loss-used",
        &[("src/a.ts", &format!("{K}{M}")), ("src/u.ts", user)],
        &[("src/a.ts", K)],
    );
    let row = s.symbol("src/a.ts:m");
    assert!(row.starts_with("BREAKING removed: "), "{row}");
    assert!(
        row.contains("at base"),
        "the users are counted at base: {row}"
    );
    assert_eq!(s.code, 2);

    let s = blast(
        "loss-body",
        &[("src/a.ts", M)],
        &[("src/a.ts", &M.replace("+ 4", "+ 5"))],
    );
    let row = s.symbol("src/a.ts:m");
    assert!(row.starts_with("SAFE modified: "), "{row}");
    assert!(
        !row.contains("no exported contract"),
        "m is exported: {row}"
    );
    assert!(row.contains("signature unchanged"), "{row}");
    assert_eq!(s.code, 0);

    // the index keeps the value of a constant as its signature
    let s = blast(
        "loss-value",
        &[("src/a.ts", "export const LIMIT = 3;\n")],
        &[("src/a.ts", "export const LIMIT = 4;\n")],
    );
    let row = s.symbol("src/a.ts:LIMIT");
    assert!(row.starts_with("SAFE modified: "), "{row}");
    assert!(row.contains("value or type changed"), "{row}");
    assert_eq!(s.code, 0);

    // nothing outside the crate can use it
    let s = blast(
        "loss-crate",
        &[
            CARGO,
            (
                "src/lib.rs",
                "pub(crate) fn half(a: i32) -> i32 { a }\npub fn k() -> i32 { 1 }\n",
            ),
        ],
        &[("src/lib.rs", "pub fn k() -> i32 { 1 }\n")],
    );
    let row = s.symbol("src/lib.rs:half");
    assert!(row.starts_with("SAFE removed: "), "{row}");
    assert!(!row.contains("no exported contract"), "{row}");
    assert!(!row.contains("use outside"), "{row}");
}

#[test]
fn a_shifted_overload_is_the_same_symbol() {
    let java =
        "public class R {\n  public void old(int a) { }\n  public void old(String s) { }\n}\n";
    let ts = "export class B {\n  n = 1;\n  get v(): number { return this.n; }\n  set v(x: number) { this.n = x; }\n}\n";
    for (name, file, base, from, to) in [
        (
            "java",
            "R.java",
            java,
            "  public void old(int",
            "  // note\n  public void old(int",
        ),
        ("ts", "src/b.ts", ts, "  get v", "  // note\n  get v"),
    ] {
        let head = base
            .replace(from, to)
            .replace("String s) { }", "String s) { int x = 1; }")
            .replace("this.n = x;", "this.n = x + 1;");
        let s = blast(
            &format!("loss-shift-{name}"),
            &[(file, base)],
            &[(file, &head)],
        );
        let changes = column(&s.data["symbols"], "change");
        assert!(
            !changes.iter().any(|c| c == "removed" || c == "added"),
            "{name}: {}",
            s.data["symbols"]
        );
        assert_eq!(s.code, 0, "{name}");
        assert!(s.nothing_lost(), "{name}: {}", s.lost());
    }
}

#[test]
fn an_overload_without_a_match_is_said_by_what_is_certain() {
    // no overload has the old signature any more: removed or changed, a loss of the contract either way
    let java =
        "public class R {\n  public void old(int a) { }\n  public void old(String s) { }\n}\n";
    let s = blast(
        "loss-overload",
        &[("R.java", java)],
        &[(
            "R.java",
            "public class R {\n  public void old(int a) { }\n  public void old(String s, int b) { int x = b; }\n}\n",
        )],
    );
    let all = s.data["symbols"].to_string();
    assert!(all.contains("removed or its signature changed"), "{all}");
    assert_eq!(s.code, 1, "{all}");

    // both still have it, and neither text is known: which is which cannot be told
    let py = "import sys\nif sys.platform == \"x\":\n    def m(a):\n        return a + 1\nelse:\n    def m(a):\n        return a + 2\n";
    let s = blast(
        "loss-unclear",
        &[("pkg/a.py", py)],
        &[(
            "pkg/a.py",
            &py.replace("a + 1", "a + 3").replace("a + 2", "a + 4"),
        )],
    );
    let changes = column(&s.data["symbols"], "change");
    assert!(changes.iter().any(|c| c == "unmatched"), "{changes:?}");
    assert!(
        s.unknown().contains("others share its name"),
        "{}",
        s.unknown()
    );
    assert!(
        !s.unknown().contains("removed or its signature"),
        "{}",
        s.unknown()
    );
    assert_eq!(s.code, 1);
    assert!(s.nothing_lost(), "{}", s.lost());
    assert!(s.unknown().contains("pkg/a.py:m"), "{}", s.unknown());
}

#[test]
fn a_move_names_both_places_and_what_the_old_file_still_gives() {
    // what the old file says after the move, and whether importers of the old path keep m
    for (name, left, kept) in [
        ("bare", "", false),
        ("reexport", "export { m } from \"./b\";\n", true),
        (
            "import-export",
            "import { m } from \"./b\";\nexport { m };\n",
            true,
        ),
        ("other-name", "export { m as y } from \"./b\";\n", false),
        ("type-only", "export type { m } from \"./b\";\n", false),
    ] {
        let s = blast(
            &format!("loss-move-{name}"),
            &[("src/a.ts", &format!("{K}{M}"))],
            &[("src/a.ts", &format!("{K}{left}")), ("src/b.ts", M)],
        );
        let moved = &s.lost()["moved"]["symbols"];
        assert_eq!(column(moved, "from"), ["src/a.ts:2"], "{name}: {}", s.data);
        assert_eq!(column(moved, "to"), ["src/b.ts:1"], "{name}");
        assert_eq!(moved[0]["oldPathKeepsIt"], kept, "{name}: {moved}");
        assert_eq!(s.code, i32::from(!kept), "{name}: {}", s.data["symbols"]);
        assert!(s.exports().is_empty(), "{name}: {}", s.lost());
    }
    // moved within one Go package: nobody names the file
    let k = "package g\n\nfunc K() int { return 1 }\n";
    let base = format!("{k}\n{GO_M}");
    let user = "package g\n\nfunc U() int { return M(1) }\n";
    for (name, to, head, code, place) in [
        (
            "package",
            "b.go",
            format!("package g\n\n{GO_M}"),
            0,
            "moved",
        ),
        (
            "test",
            "b_test.go",
            format!("package g\n\n{GO_M}"),
            2,
            "exportedSymbols",
        ),
        (
            "tag",
            "b.go",
            format!("//go:build linux\n\npackage g\n\n{GO_M}"),
            2,
            "unknown",
        ),
        (
            "suffix",
            "b_windows.go",
            format!("package g\n\n{GO_M}"),
            2,
            "unknown",
        ),
    ] {
        let s = blast(
            &format!("loss-go-{name}"),
            &[GOMOD, ("a.go", &base), ("u.go", user)],
            &[("a.go", k), (to, &head)],
        );
        assert_eq!(s.code, code, "{name}: {}", s.data["symbols"]);
        for at in ["moved", "exportedSymbols", "unknown"] {
            let found = s.lost()[at].to_string().contains("a.go:");
            assert_eq!(found, at == place, "{name} {at}: {}", s.lost());
        }
    }
}

#[test]
fn a_move_that_is_not_certain_is_not_known() {
    let edited = M.replace("+ 4", "+ 5");
    for (name, head) in [
        (
            "edited",
            vec![("src/a.ts", K), ("src/b.ts", edited.as_str())],
        ),
        (
            "two",
            vec![("src/a.ts", K), ("src/b.ts", M), ("src/c.ts", M)],
        ),
    ] {
        let s = blast(
            &format!("loss-maybe-{name}"),
            &[("src/a.ts", &format!("{K}{M}"))],
            &head,
        );
        assert_eq!(s.code, 1, "{name}: {}", s.data["symbols"]);
        assert!(s.unknown().contains("src/a.ts:"), "{name}: {}", s.lost());
        assert!(s.exports().is_empty(), "{name}: {}", s.lost());
        assert_eq!(
            s.lost()["moved"]["symbols"],
            serde_json::json!([]),
            "{name}"
        );
    }
}

#[test]
fn a_renamed_file_proves_no_pair() {
    let n = "export function n(a: number): number {\n  return a - 1;\n}\n";
    let s = blast(
        "loss-rename",
        &[("src/a.ts", &format!("{K}{M}{n}"))],
        &[
            ("src/a.ts", "-"),
            ("src/b.ts", &format!("{K}{M}{}", n.replace("- 1", "- 2"))),
        ],
    );
    let moved = column(&s.lost()["moved"]["symbols"], "from");
    assert!(moved.contains(&"src/a.ts:2".to_string()), "{}", s.lost());
    assert!(
        !moved.contains(&"src/a.ts:6".to_string()),
        "n was edited: {}",
        s.lost()
    );
    assert!(s.unknown().contains("src/a.ts:n"), "{}", s.lost());
    assert!(s.exports().is_empty(), "{}", s.lost());
}

#[test]
fn a_reexport_that_goes_is_said() {
    let py = "def m(a):\n    return a\n";
    let rs = "pub fn m() -> i32 { 1 }\n";
    for (name, file, base, head, rest, at) in [
        (
            "ts",
            "src/index.ts",
            format!("export {{\n  m,\n}} from \"./a\";\n{K}"),
            K.to_string(),
            ("src/a.ts", M),
            "reexports",
        ),
        (
            "rs",
            "src/lib.rs",
            "mod a;\npub use a::m;\n".into(),
            "mod a;\n".into(),
            ("src/a.rs", rs),
            "reexports",
        ),
        (
            "py",
            "pkg/__init__.py",
            "from .a import m\nK = 1\n".into(),
            "K = 1\n".into(),
            ("pkg/a.py", py),
            "unknown",
        ),
        (
            "star",
            "src/index.ts",
            format!("export * from \"./a\";\n{K}"),
            K.to_string(),
            ("src/a.ts", M),
            "unknown",
        ),
    ] {
        let s = blast(
            &format!("loss-reexport-{name}"),
            &[CARGO, (file, &base), rest],
            &[(file, &head)],
        );
        assert_eq!(s.code, 1, "{name}: {}", s.data["symbols"]);
        assert!(
            s.lost()[at].to_string().contains(file),
            "{name}: {}",
            s.lost()
        );
        assert!(
            !s.data.to_string().contains("no user found"),
            "{name}: {}",
            s.data
        );
    }
    // a plain import, a private name and a name that is still bound are no re-export
    for (name, file, base, head, rest) in [
        (
            "ts-import",
            "src/index.ts",
            "import { m } from \"./a\";\nexport function u(): number {\n  return m(1);\n}\n",
            "export function u(): number {\n  return 1;\n}\n",
            ("src/a.ts", M),
        ),
        (
            "py-private",
            "pkg/__init__.py",
            "from .a import _m\nK = 1\n",
            "K = 1\n",
            ("pkg/a.py", "def _m(a):\n    return a\n"),
        ),
        (
            "py-bound",
            "pkg/__init__.py",
            "from .a import m\nK = 1\n",
            "K = 1\nm = 2\n",
            ("pkg/a.py", py),
        ),
    ] {
        let s = blast(
            &format!("loss-{name}"),
            &[(file, base), rest],
            &[(file, head)],
        );
        assert_eq!(
            s.lost()["reexports"],
            serde_json::json!([]),
            "{name}: {}",
            s.data
        );
        assert_eq!(s.lost()["unknown"], serde_json::json!([]), "{name}");
    }
}

fn routes(paths: &[&str]) -> String {
    let mut t = "import express from \"express\";\nconst app = express();\n".to_string();
    for p in paths {
        t.push_str(&format!(
            "function {p}(req: any, res: any) {{ res.send(\"{p}\"); }}\napp.get(\"/{p}\", {p});\n"
        ));
    }
    t
}

#[test]
fn entry_points_are_lost_moved_or_still_there() {
    let (both, one) = (routes(&["list", "save"]), routes(&["list"]));
    let s = blast("loss-route", &[("src/x.ts", &both)], &[("src/x.ts", &one)]);
    assert_eq!(s.code, 2);
    let lost = &s.lost()["entryPoints"];
    assert_eq!(column(lost, "detail"), ["GET /save"], "{}", s.lost());
    assert!(
        lost[0]["at"].as_str().unwrap().starts_with("src/x.ts:"),
        "{lost}"
    );

    let s = blast(
        "loss-route-moved",
        &[("src/x.ts", &both)],
        &[("src/x.ts", &one), ("src/y.ts", &routes(&["save"]))],
    );
    assert_eq!(s.lost()["entryPoints"], serde_json::json!([]), "{}", s.data);
    let moved = &s.lost()["moved"]["entryPoints"];
    assert_eq!(column(moved, "detail"), ["GET /save"], "{}", s.lost());
    assert!(
        moved[0]["to"].as_str().unwrap().starts_with("src/y.ts:"),
        "{moved}"
    );

    // registered twice, one of them goes: the route is still served
    let save = routes(&["save"]);
    let s = blast(
        "loss-route-twice",
        &[("src/x.ts", &save), ("src/y.ts", &save)],
        &[("src/y.ts", K)],
    );
    assert_eq!(s.lost()["entryPoints"], serde_json::json!([]), "{}", s.data);
    let still = s.lost()["unknown"].to_string() + &s.lost()["still"].to_string();
    assert!(
        still.contains("GET /save") && still.contains("src/x.ts:"),
        "{}",
        s.lost()
    );
}

#[test]
fn effects_are_followed_to_where_they_are_now() {
    let file = |save: &str, other: &str| {
        format!(
            "import {{ writeFileSync }} from \"node:fs\";\nexport function save(a: string): string {{\n{save}  return a;\n}}\nexport function other(a: string): string {{\n{other}  return a + a;\n}}\n"
        )
    };
    let write = "  writeFileSync(\"log.txt\", a);\n";
    for (name, base, head, lost, moved) in [
        ("gone", file(write, ""), file("", ""), 1, 0),
        ("moved", file(write, ""), file("", write), 0, 1),
        ("still", file(write, write), file("", write), 1, 0),
    ] {
        let s = blast(
            &format!("loss-effect-{name}"),
            &[("src/a.ts", &base)],
            &[("src/a.ts", &head)],
        );
        assert_eq!(s.code, 1, "{name}");
        let count = |v: &Value| v.as_array().map(Vec::len);
        assert_eq!(
            count(&s.lost()["effects"]),
            Some(lost),
            "{name}: {}",
            s.data
        );
        assert_eq!(
            count(&s.lost()["moved"]["effects"]),
            Some(moved),
            "{name}: {}",
            s.lost()
        );
        if name == "still" {
            let row = s.lost()["effects"][0].to_string();
            assert!(row.contains("src/a.ts:other"), "where it still is: {row}");
        }
    }
}

#[test]
fn both_commands_show_the_loss_and_the_size_in_text() {
    let test = "import { m } from \"./a\";\nexport const helper = 1;\nm(1);\n";
    let private = "function inner(a: number): number {\n  return a;\n}\n";
    let root = repo(
        "loss-text",
        &[
            ("src/a.ts", &format!("{K}{M}{private}")),
            ("src/a.test.ts", test),
        ],
        &[
            ("src/a.ts", K),
            ("src/a.test.ts", "export const other = 1;\n"),
        ],
    );
    for args in [&["blast", "--base", "HEAD"][..], &["review"]] {
        let command = args[0];
        let r = skim(&root, args);
        assert!(r.stdout.contains("Lost"), "{command}: {}", r.stdout);
        assert!(r.stdout.contains("src/a.ts:2"), "{command}: {}", r.stdout);
        assert!(
            r.stdout
                .contains("also removed, not listed: 1 not exported, 1 in tests"),
            "{command}: {}",
            r.stdout
        );
        assert!(
            r.stdout.contains("production +0 -7, tests +1 -3"),
            "{command}: {}",
            r.stdout
        );
        assert!(
            !r.stdout.contains("a.ts:inner [function] removed"),
            "{command}: {}",
            r.stdout
        );
        let j = skim(&root, &[args, &["--json"]].concat());
        let v: Value = serde_json::from_str(&j.stdout).unwrap();
        let lost = &v["data"]["lost"];
        assert_eq!(
            column(&lost["exportedSymbols"], "target"),
            ["src/a.ts:m"],
            "{command}"
        );
        assert_eq!(lost["counts"]["notExported"], 1, "{command}: {lost}");
        assert_eq!(lost["counts"]["inTests"], 1, "{command}: {lost}");
    }
    let root = repo("loss-none", &[("src/a.ts", K)], &[("src/b.ts", K)]);
    let r = skim(&root, &["blast", "--base", "HEAD"]);
    assert!(r.stdout.contains("none found"), "{}", r.stdout);
    assert!(r.stdout.contains("not checked"), "{}", r.stdout);
}

/// The links blast calls broken after replacing from by to in one file of the two-service workspace.
fn links(file: &str, from: &str, to: &str) -> (Vec<String>, Value) {
    links_after("", &[(file, from, to)])
}

/// The same for several edits; more: what the file of the payments service holds at its end on both sides.
fn links_after(more: &str, edits: &[(&str, &str, &str)]) -> (Vec<String>, Value) {
    let fx = Fixture::new("workspace");
    let main = fx.root.join("payments/app/main.py");
    let text = std::fs::read_to_string(&main).unwrap();
    std::fs::write(&main, format!("{text}{more}")).unwrap();
    fx.commit_all();
    for (file, from, to) in edits {
        let path = fx.root.join(file);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(text.contains(from), "{from} not in {file}");
        std::fs::write(&path, text.replacen(from, to, 1)).unwrap();
    }
    let r = skim(&fx.root, &["blast", "--base", "HEAD", "--json"]);
    assert!((0..3).contains(&r.code), "{}{}", r.stdout, r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    (column(&v["data"]["links"], "change"), v["data"].clone())
}

#[test]
fn a_link_survives_a_shift_of_its_consumer_or_handler() {
    let consumer = "export async function startCaptureConsumer";
    let events = "orders/src/events.ts";
    // the consumer is a callback, named for its line
    let (changes, data) = links(events, consumer, &format!("// note\n{consumer}"));
    assert_eq!(changes, Vec::<String>::new(), "{}", data["links"]);
    // a function of the handler's name above it takes the plain id
    let app = "@app.post(\"/payments\")";
    let main = "payments/app/main.py";
    let (changes, data) = links(
        main,
        app,
        &format!("def create_payment(a, b):\n    return a\n\n\n{app}"),
    );
    assert_eq!(changes, Vec::<String>::new(), "{}", data["links"]);
    // what really breaks is still said
    let (changes, _) = links(
        events,
        "topic: \"payments.captured\"",
        "topic: \"payments.taken\"",
    );
    assert_eq!(changes, ["topic-unlinked"]);
    let (changes, _) = links(
        main,
        "create_payment(req: dict)",
        "create_payment(req: dict, b: int)",
    );
    assert_eq!(changes, ["handler-changed"]);
}

#[test]
fn a_file_the_index_leaves_out_on_one_side_lost_nothing() {
    let s = blast(
        "loss-excluded",
        &[("src/a.ts", &format!("{K}{M}"))],
        &[
            ("src/a.ts", &format!("{K}{M}// note\n")),
            (".skim-rules.yaml", "exclude: ['src/a\\.ts$']\n"),
        ],
    );
    assert!(s.nothing_lost(), "{}", s.lost());
    assert!(s.unknown().contains("src/a.ts"), "{}", s.lost());
    let changes = column(&s.data["symbols"], "change");
    assert!(!changes.iter().any(|c| c == "removed"), "{changes:?}");
}

#[test]
fn a_python_or_rust_file_can_keep_what_moved_out_of_it() {
    let py = "def m(a):\n    b = a * 7\n    return b + 4\n";
    let rs = "pub fn m(a: i32) -> i32 {\n    let b = a * 7;\n    b + 4\n}\n";
    let lib = ("src/lib.rs", "pub mod a;\npub mod b;\n");
    for (name, from, to, left, text, kept) in [
        ("py", "pkg/a.py", "pkg/b.py", "from .b import m\n", py, true),
        ("py-bare", "pkg/a.py", "pkg/b.py", "", py, false),
        (
            "rs",
            "src/a.rs",
            "src/b.rs",
            "pub use crate::b::m;\n",
            rs,
            true,
        ),
        (
            "rs-private",
            "src/a.rs",
            "src/b.rs",
            "use crate::b::m;\n",
            rs,
            false,
        ),
    ] {
        let rest = if name.starts_with("py") {
            "K = 1\n"
        } else {
            "pub const K: i32 = 1;\n"
        };
        let s = blast(
            &format!("loss-keeps-{name}"),
            &[
                CARGO,
                lib,
                ("pkg/__init__.py", ""),
                (from, &format!("{rest}{text}")),
                (to, rest),
            ],
            &[
                (from, &format!("{left}{rest}")),
                (to, &format!("{rest}{text}")),
            ],
        );
        let moved = &s.lost()["moved"]["symbols"];
        assert_eq!(moved[0]["oldPathKeepsIt"], kept, "{name}: {}", s.lost());
        assert_eq!(s.code, i32::from(!kept), "{name}: {}", s.data["symbols"]);
    }
}

#[test]
fn binary_files_have_no_lines() {
    let root = repo(
        "loss-binary",
        &[("src/a.ts", K)],
        &[("src/a.ts", &format!("{K}{M}"))],
    );
    std::fs::write(root.join("data.bin"), b"a\0b\nc\nd\n").unwrap();
    std::fs::write(root.join("notes.txt"), "a\nb\n").unwrap();
    let r = skim(&root, &["blast", "--base", "HEAD", "--json"]);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let size = &v["data"]["lost"]["size"];
    assert_eq!(size["production"]["added"], 4, "{size}");
    assert_eq!(size["other"]["added"], 2, "{size}");
}

#[test]
fn a_class_is_told_once_with_its_members() {
    let class =
        "export class C {\n  one(): number { return 1; }\n  two(): number { return 2; }\n}\n";
    let base = format!("{K}{class}");
    let s = blast("loss-class", &[("src/a.ts", &base)], &[("src/a.ts", K)]);
    assert_eq!(s.exports(), ["src/a.ts:C"], "{}", s.lost());
    let what = s.lost()["exportedSymbols"][0]["what"].to_string();
    assert!(what.contains("2 exported member(s)"), "{what}");
    // a member that goes alone is told itself
    let s = blast(
        "loss-member",
        &[("src/a.ts", &base)],
        &[(
            "src/a.ts",
            &base.replace("  two(): number { return 2; }\n", ""),
        )],
    );
    assert_eq!(s.exports(), ["src/a.ts:C.two"], "{}", s.lost());
}

#[test]
fn a_reexport_can_move_to_another_file() {
    let line = "export { m } from \"./a\";\n";
    let s = blast(
        "loss-reexport-moved",
        &[
            ("src/a.ts", M),
            ("src/x.ts", &format!("{line}{K}")),
            ("src/y.ts", K),
        ],
        &[("src/x.ts", K), ("src/y.ts", &format!("{line}{K}"))],
    );
    assert_eq!(s.lost()["reexports"], serde_json::json!([]), "{}", s.lost());
    let moved = &s.lost()["moved"]["reexports"];
    assert_eq!(column(moved, "to"), ["src/y.ts:1"], "{}", s.lost());
    assert_eq!(s.code, 1);
}

#[test]
fn visibility_and_annotations_are_no_signature() {
    let s = blast(
        "loss-narrowed",
        &[CARGO, ("src/lib.rs", "pub fn m(a: i32) -> i32 { a }\n")],
        &[("src/lib.rs", "pub(crate) fn m(a: i32) -> i32 { a }\n")],
    );
    assert_eq!(s.code, 1, "{}", s.data["symbols"]);
    assert_eq!(s.exports(), ["src/lib.rs:m"], "{}", s.lost());
    let row = s.symbol("src/lib.rs:m");
    assert!(row.contains("visible only inside its crate"), "{row}");

    let java = "public class R {\n  public void old(int a) { }\n}\n";
    let s = blast(
        "loss-annotated",
        &[("R.java", java)],
        &[(
            "R.java",
            &java.replace("  public void", "  @Deprecated\n  public void"),
        )],
    );
    let row = s.symbol("R.java:R.old");
    assert!(row.starts_with("SAFE modified: "), "{row}");
    assert!(row.contains("annotations"), "{row}");
    assert!(s.nothing_lost(), "{}", s.lost());
}

#[test]
fn a_move_in_a_language_without_file_imports_claims_nothing_of_its_users() {
    let java = "public class R {\n  public int old(int a) { return a * 7; }\n}\n";
    let s = blast(
        "loss-java-move",
        &[("a/R.java", java)],
        &[("a/R.java", "-"), ("b/R.java", java)],
    );
    let moved = &s.lost()["moved"]["symbols"];
    assert_eq!(column(moved, "name"), ["R"], "{}", s.lost());
    assert_eq!(moved[0]["oldPathKeepsIt"], Value::Null, "{moved}");
    assert_eq!(s.code, 1);
}

#[test]
fn an_effect_that_may_be_another_one_is_not_known() {
    let f = |n: &str, body: &str| {
        format!("export function {n}(a: string): string {{\n{body}  return a;\n}}\n")
    };
    let head = "import { writeFileSync } from \"node:fs\";\n";
    let write = "  writeFileSync(\"log.txt\", a);\n";
    let s = blast(
        "loss-effect-two",
        &[(
            "src/a.ts",
            &format!(
                "{head}{}{}{}",
                f("one", write),
                f("two", ""),
                f("three", "")
            ),
        )],
        &[(
            "src/a.ts",
            &format!(
                "{head}{}{}{}",
                f("one", ""),
                f("two", write),
                f("three", write)
            ),
        )],
    );
    assert_eq!(s.lost()["effects"], serde_json::json!([]), "{}", s.lost());
    assert_eq!(
        s.lost()["moved"]["effects"],
        serde_json::json!([]),
        "{}",
        s.lost()
    );
    assert!(s.unknown().contains("src/a.ts:one"), "{}", s.lost());
}

#[test]
fn the_html_report_and_the_ci_summary_show_the_loss() {
    let root = repo(
        "loss-surfaces",
        &[("src/a.ts", &format!("{K}{M}"))],
        &[("src/a.ts", K)],
    );
    let r = skim(&root, &["report", "--base", "HEAD", "--out", "out.html"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let html = std::fs::read_to_string(root.join("out.html")).unwrap();
    assert!(html.contains("<h3>Lost</h3><pre>exported symbols lost: 1"));
    let r = skim(&root, &["ci", "--base", "HEAD", "--format", "markdown"]);
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("Lost") && r.stdout.contains("src/a.ts:m"),
        "{}",
        r.stdout
    );
}

#[test]
fn an_exported_helper_of_a_test_is_no_contract() {
    let s = blast(
        "loss-test-helper",
        &[("src/a.test.ts", &format!("{K}{M}"))],
        &[("src/a.test.ts", K)],
    );
    let row = s.symbol("src/a.test.ts:m");
    assert!(row.starts_with("SAFE removed: "), "{row}");
    assert_eq!(s.code, 0);
    assert!(s.nothing_lost(), "{}", s.lost());
    assert_eq!(s.lost()["counts"]["inTests"], 1, "{}", s.lost());
}

#[test]
fn a_move_compares_what_is_nested() {
    let outer = |n: &str| {
        format!(
            "export function m(a: number): number {{\n  function h(x: number): number {{\n    return x + {n};\n  }}\n  return h(a);\n}}\n"
        )
    };
    for (name, text, moved) in [("same", outer("1"), 1), ("edited", outer("2"), 0)] {
        let s = blast(
            &format!("loss-nested-{name}"),
            &[("src/a.ts", &format!("{K}{}", outer("1")))],
            &[("src/a.ts", K), ("src/b.ts", &text)],
        );
        let rows = s.lost()["moved"]["symbols"].as_array().unwrap().len();
        assert_eq!(rows, moved, "{name}: {}", s.lost());
        assert_eq!(
            s.unknown().contains("src/a.ts:m"),
            moved == 0,
            "{name}: {}",
            s.lost()
        );
    }
}

#[test]
fn a_move_that_loses_the_export_is_a_loss() {
    let bare = M.replace("export ", "");
    // the export stands apart from the text, which stays equal
    let s = blast(
        "loss-hidden-move",
        &[("src/a.ts", &format!("{K}{bare}export {{ m }};\n"))],
        &[("src/a.ts", K), ("src/b.ts", &bare)],
    );
    assert_eq!(s.exports(), ["src/a.ts:m"], "{}", s.lost());
    let row = s.symbol("src/b.ts:m");
    assert!(row.contains("it is not exported there"), "{row}");
    assert_eq!(s.code, 1);
    // "export" is part of the text: without it the text is another one
    let s = blast(
        "loss-hidden-edit",
        &[("src/a.ts", &format!("{K}{M}"))],
        &[("src/a.ts", K), ("src/b.ts", &bare)],
    );
    assert!(s.unknown().contains("src/a.ts:m"), "{}", s.lost());
}

#[test]
fn an_effect_with_an_unread_target_is_not_followed() {
    let f = |a: &str, b: &str| {
        format!(
            "from kafka import KafkaConsumer\n\ndef one(t):\n{a}    return t\n\ndef two(t):\n{b}    return t\n"
        )
    };
    let open = "    c = KafkaConsumer()\n";
    let s = blast(
        "loss-effect-unread",
        &[("pkg/a.py", &f(open, ""))],
        &[("pkg/a.py", &f("", open))],
    );
    assert_eq!(
        s.lost()["moved"]["effects"],
        serde_json::json!([]),
        "{}",
        s.data
    );
    assert!(s.unknown().contains("pkg/a.py:one"), "{}", s.data);
}

#[test]
fn two_files_that_lose_one_text_do_not_share_its_new_place() {
    let both = format!("{K}{M}");
    let s = blast(
        "loss-two-bases",
        &[("src/a.ts", &both), ("src/c.ts", &both)],
        &[("src/a.ts", K), ("src/c.ts", K), ("src/b.ts", M)],
    );
    assert_eq!(
        s.lost()["moved"]["symbols"],
        serde_json::json!([]),
        "{}",
        s.lost()
    );
    for f in ["src/a.ts:m", "src/c.ts:m"] {
        assert!(s.unknown().contains(f), "{f}: {}", s.lost());
    }
}

/// A handler, publisher or consumer that is not matched hides no broken link that the head shows without it.
#[test]
fn a_broken_link_is_told_when_its_ends_are_not_matched() {
    let (events, main) = ("orders/src/events.ts", "payments/app/main.py");
    // a second function of the handler's name, edited too: which is which is not told
    let two = "\n\n@app.get(\"/other\")\ndef create_payment(a, b):\n    return a\n";
    let edited = (
        main,
        "def create_payment(a, b):\n    return a",
        "def create_payment(a, b, c):\n    return b",
    );
    let signature = (
        main,
        "create_payment(req: dict)",
        "create_payment(req: dict, b: int)",
    );
    let sent = (
        main,
        "producer.send(\"payments.captured\"",
        "producer.send(\"payments.taken\"",
    );
    let body = (main, "return {\"ok\": True}", "return {\"ok\": False}");
    let topic = (
        events,
        "topic: \"payments.captured\"",
        "topic: \"payments.taken\"",
    );
    let callback = (events, "console.log(\"captured\"", "console.log(\"got\"");
    let renamed = (
        main,
        "create_payment(req: dict)",
        "make_payment(req: dict, b: int)",
    );
    // label, what main.py holds more on both sides, file and text and what replaces it, the links told
    type Case<'a> = (
        &'a str,
        &'a str,
        Vec<(&'a str, &'a str, &'a str)>,
        &'a [&'a str],
    );
    let cases: [Case; 8] = [
        (
            "signature",
            two,
            vec![signature, edited],
            &["handler-changed"],
        ),
        (
            "signature-and-topic",
            two,
            vec![signature, sent, edited],
            &["handler-changed", "topic-unlinked"],
        ),
        ("topic", two, vec![sent, edited], &["topic-unlinked"]),
        (
            "consumer-topic-and-body",
            "",
            vec![topic, callback],
            &["topic-unlinked"],
        ),
        // nothing breaks
        ("bodies", two, vec![body, edited], &[]),
        ("callback", "", vec![callback], &[]),
        // the route goes to a handler of another name
        ("renamed", two, vec![renamed, edited], &[]),
        // a comment, and the topic as it was
        (
            "comment",
            two,
            vec![(main, "@app.post", "# note\n@app.post"), edited],
            &[],
        ),
    ];
    let mut bad = Vec::new();
    for (label, more, edits, want) in cases {
        let (got, data) = links_after(more, &edits);
        if got != want {
            bad.push(format!(
                "CASE {label}: {got:?}, not {want:?}; {}",
                data["lost"]["unknown"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    // a consumer only one index holds was not read: that breaks nothing for certain
    let (got, data) = links_after(
        "",
        &[(".skim-rules.yaml", "", "exclude: ['events\\.ts$']\n")],
    );
    assert_eq!(got, Vec::<String>::new());
    let unknown = data["lost"]["unknown"].to_string();
    assert!(unknown.contains("payments.captured"), "{unknown}");
}

/// Source of a function with these parameters, the file it stands in, and the files around it with a user in another one.
fn with_head(lang: &str, params: &[String], first: &str) -> (&'static str, String) {
    let typed = |sep: &str, ty: &str| {
        params
            .iter()
            .map(|p| format!("{p}{sep}{ty}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match lang {
        "python" => (
            "p/m.py",
            format!("def run({}):\n    return {first}\n", typed(": ", "int")),
        ),
        "python method" => (
            "p/m.py",
            format!(
                "class Api:\n    def run(self, {}):\n        return {first}\n",
                typed(": ", "int")
            ),
        ),
        "rust" => (
            "src/m.rs",
            format!(
                "pub fn run({}) -> i32 {{\n    {first}\n}}\n",
                typed(": ", "i32")
            ),
        ),
        "go" => (
            "m/m.go",
            format!(
                "package m\n\nfunc Run({}) int {{\n\treturn {first}\n}}\n",
                typed(" ", "int")
            ),
        ),
        "java" => (
            "p/M.java",
            format!(
                "package p;\n\npublic class M {{\n    public int run({}) {{\n        return {first};\n    }}\n}}\n",
                params
                    .iter()
                    .map(|p| format!("int {p}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        _ => unreachable!("{lang}"),
    }
}

fn user_of(lang: &str, args: usize) -> Vec<(&'static str, String)> {
    let args = vec!["1"; args].join(", ");
    match lang {
        "python" => vec![
            ("p/__init__.py", String::new()),
            (
                "p/u.py",
                format!("from p.m import run\n\n\ndef go():\n    return run({args})\n"),
            ),
        ],
        "python method" => vec![
            ("p/__init__.py", String::new()),
            (
                "p/u.py",
                format!("from p.m import Api\n\n\ndef go():\n    return Api().run({args})\n"),
            ),
        ],
        "rust" => vec![
            (CARGO.0, CARGO.1.to_string()),
            ("src/lib.rs", "pub mod m;\npub mod u;\n".to_string()),
            (
                "src/u.rs",
                format!("use crate::m::run;\n\npub fn go() -> i32 {{\n    run({args})\n}}\n"),
            ),
        ],
        "go" => vec![
            (GOMOD.0, GOMOD.1.to_string()),
            (
                "u/u.go",
                format!(
                    "package u\n\nimport \"ex.com/g/m\"\n\nfunc Go() int {{\n\treturn m.Run({args})\n}}\n"
                ),
            ),
        ],
        "java" => vec![(
            "p/U.java",
            format!(
                "package p;\n\npublic class U {{\n    public int go() {{\n        return new M().run({args});\n    }}\n}}\n"
            ),
        )],
        _ => unreachable!("{lang}"),
    }
}

/// The index keeps 200 characters of a head: what stands behind them must count like what stands before them.
#[test]
fn a_long_head_is_compared_to_its_end() {
    let mut bad = Vec::new();
    for lang in ["python", "python method", "rust", "go", "java"] {
        for edit in ["goes", "comes", "front", "body"] {
            let mut codes = Vec::new();
            for long in [false, true] {
                let mut params = vec!["first".to_string()];
                if long {
                    params.extend((0..12).map(|i| format!("a_parameter_with_number_{i:02}")));
                }
                params.push("last".into());
                let mut now = params.clone();
                let mut body = "first * 7";
                match edit {
                    "goes" => {
                        now.pop();
                    }
                    "comes" => now.push("more".into()),
                    "front" => now.insert(0, "zero".into()),
                    _ => body = "first * 9",
                }
                let (file, old) = with_head(lang, &params, "first * 7");
                let (_, new) = with_head(lang, &now, body);
                assert_eq!(old.find("last").unwrap() > 260, long, "{lang}");
                let around = user_of(lang, params.len());
                let mut base: Vec<(&str, &str)> =
                    around.iter().map(|(f, t)| (*f, t.as_str())).collect();
                base.push((file, &old));
                let label = format!("head-{}-{edit}-{long}", lang.replace(' ', "-"));
                let seen = blast(&label, &base, &[(file, &new)]);
                println!("GOT {label} {}", seen.code);
                codes.push(seen.code);
            }
            if codes[0] != codes[1] || (codes[0] == 0) != (edit == "body") {
                bad.push(format!(
                    "{lang}, {edit}: short {}, long {}",
                    codes[0], codes[1]
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Without a user a changed long head is a warning, as a short one is.
#[test]
fn a_long_head_without_a_user_is_watch() {
    let params = |last: &str| -> Vec<String> {
        (0..12)
            .map(|i| format!("a_parameter_with_number_{i:02}"))
            .chain([last.to_string()])
            .collect()
    };
    let (file, old) = with_head("python", &params("last"), "1");
    let (_, new) = with_head("python", &params("other"), "1");
    let seen = blast("head-no-user", &[(file, &old)], &[(file, &new)]);
    assert_eq!(seen.code, 1, "{}", seen.data["symbols"]);
    assert!(
        seen.symbol("p/m.py:run")
            .contains("exported signature changed"),
        "{}",
        seen.symbol("p/m.py:run")
    );
}

/// No symbol of the name has the long head any more: the contract is gone, whichever of them it is now.
#[test]
fn a_long_head_that_no_overload_has_any_more_is_gone() {
    let params = |ty: &str| {
        (0..12)
            .map(|i| format!("a_parameter_with_number_{i:02}: {ty}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let old = format!("def run({}):\n    return 1\n", params("int"));
    let new = format!(
        "import typing as t\n\n\n@t.overload\ndef run({}): ...\n\n\n@t.overload\ndef run({}): ...\n\n\ndef run({}):\n    return 2\n",
        params("str"),
        params("bytes"),
        params("object")
    );
    let user = "from p.m import run\n\n\ndef go(x):\n    return run(*x)\n";
    let seen = blast(
        "head-overloads",
        &[("p/__init__.py", ""), ("p/m.py", &old), ("p/u.py", user)],
        &[("p/m.py", &new)],
    );
    assert_eq!(seen.code, 2, "{}", seen.data["symbols"]);
}

/// A field is cut like a head.
#[test]
fn a_long_field_is_compared_to_its_end() {
    for n in [2, 60] {
        let field = |last: &str| {
            format!(
                "pub struct S {{\n    pub table: ({}{last}),\n}}\n",
                "i32, ".repeat(n)
            )
        };
        let (old, new) = (field("u8"), field("u16"));
        let seen = blast(
            &format!("head-field-{n}"),
            &[CARGO, ("src/lib.rs", "pub mod m;\n"), ("src/m.rs", &old)],
            &[("src/m.rs", &new)],
        );
        let row = seen.symbol("src/m.rs:S.table");
        assert!(row.contains("value or type changed"), "{n}: {row}");
    }
}

/// The handler of a route other services call is compared to the end of its head too, matched or not.
#[test]
fn a_handler_with_a_long_head_is_compared_to_its_end() {
    let params = (0..12)
        .map(|i| format!("a_parameter_with_number_{i:02}: int = 0"))
        .collect::<Vec<_>>()
        .join(", ");
    let short = "create_payment(req: dict)";
    let long = format!("create_payment(req: dict, {params}, last: int = 0)");
    let less = format!("create_payment(req: dict, {params})");
    let two = "\n\n@app.get(\"/other\")\ndef create_payment(a, b):\n    return a\n";
    let edited = (
        "def create_payment(a, b):\n    return a",
        "def create_payment(a, b, c):\n    return b",
    );
    let body = ("return {\"ok\": True}", "return {\"ok\": False}");
    let mut bad = Vec::new();
    for (label, more, edits, want) in [
        ("matched", "", vec![(long.as_str(), less.as_str())], true),
        ("matched, body", "", vec![body], false),
        (
            "not matched",
            two,
            vec![(long.as_str(), less.as_str()), edited],
            true,
        ),
        ("not matched, body", two, vec![body, edited], false),
    ] {
        let fx = Fixture::new("workspace");
        let main = fx.root.join("payments/app/main.py");
        let text = std::fs::read_to_string(&main).unwrap();
        assert!(text.contains(short));
        let mut text = format!("{}{more}", text.replacen(short, &long, 1));
        std::fs::write(&main, &text).unwrap();
        fx.commit_all();
        for (from, to) in edits {
            assert!(text.contains(from), "{label}: {from}");
            text = text.replacen(from, to, 1);
        }
        std::fs::write(&main, &text).unwrap();
        let r = skim(&fx.root, &["blast", "--base", "HEAD", "--json"]);
        assert!((0..3).contains(&r.code), "{}{}", r.stdout, r.stderr);
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        let got = column(&v["data"]["links"], "change");
        let expected: &[&str] = if want { &["handler-changed"] } else { &[] };
        if got != expected {
            bad.push(format!(
                "{label}: {got:?}, {}",
                v["data"]["lost"]["unknown"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// What blast answers to an edit of one file, with the row of a symbol.
struct HeadCase {
    label: &'static str,
    around: &'static [(&'static str, &'static str)],
    file: &'static str,
    old: &'static str,
    new: &'static str,
    code: i32,
}

fn head_cases(cases: &[HeadCase]) {
    let mut bad = Vec::new();
    for c in cases {
        assert_ne!(c.old, c.new, "{}", c.label);
        let mut base = c.around.to_vec();
        base.push((c.file, c.old));
        let seen = blast(&format!("part-{}", c.label), &base, &[(c.file, c.new)]);
        println!("GOT {} {} wanted {}", c.label, seen.code, c.code);
        if seen.code != c.code {
            bad.push(format!(
                "{}: {}, not {}; {}",
                c.label, seen.code, c.code, seen.data["symbols"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

const PY_USER: &[(&str, &str)] = &[
    ("p/__init__.py", ""),
    (
        "p/u.py",
        "from p.m import Api, run\n\n\ndef go():\n    return run(1, 2), Api()\n",
    ),
];
const RS_USER: &[(&str, &str)] = &[
    CARGO,
    ("src/lib.rs", "pub mod m;\npub mod u;\n"),
    (
        "src/u.rs",
        "use crate::m::run;\n\npub fn go() -> i32 {\n    run(1, 2)\n}\n",
    ),
];
const GO_USER: &[(&str, &str)] = &[
    GOMOD,
    (
        "u/u.go",
        "package u\n\nimport \"ex.com/g/m\"\n\nfunc Go() int {\n\treturn m.Run(1, 2)\n}\n",
    ),
];
const JAVA_USER: &[(&str, &str)] = &[(
    "p/U.java",
    "package p;\n\npublic class U {\n    public int go(M m) {\n        return m.run(1, 2);\n    }\n}\n",
)];

/// A comment in a head is no part of the signature; what only looks like one in a string is.
#[test]
fn a_comment_in_a_head_is_no_signature() {
    let case = |label, around, file, old, new, code| HeadCase {
        label,
        around,
        file,
        old,
        new,
        code,
    };
    const PY: &str = "class Api:\n    x = 1\n\n\ndef run(a, b=\"#1\"):\n    return a\n";
    const RS: &str = "pub fn run(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    const GO: &str = "package m\n\nfunc Run(a int, b int) int {\n\treturn a + b\n}\n";
    const JAVA: &str = "package p;\n\npublic class M {\n    public int run(int a, int b) {\n        return a + b;\n    }\n}\n";
    head_cases(&[
        case(
            "py-def-line",
            PY_USER,
            "p/m.py",
            PY,
            "class Api:\n    x = 1\n\n\ndef run(a, b=\"#1\"):  # noqa\n    return a\n",
            0,
        ),
        case(
            "py-class-line",
            PY_USER,
            "p/m.py",
            PY,
            "class Api:  # type: ignore[misc]\n    x = 1\n\n\ndef run(a, b=\"#1\"):\n    return a\n",
            0,
        ),
        case(
            "py-before-body",
            PY_USER,
            "p/m.py",
            PY,
            "class Api:\n    x = 1\n\n\ndef run(a, b=\"#1\"):\n    # why\n    return a\n",
            0,
        ),
        case(
            "py-between",
            PY_USER,
            "p/m.py",
            "class Api:\n    x = 1\n\n\ndef run(\n    a,\n    b=\"#1\",\n):\n    return a\n",
            "class Api:\n    x = 1\n\n\ndef run(\n    a,  # first\n    b=\"#1\",\n):\n    return a\n",
            0,
        ),
        case(
            "py-in-string",
            PY_USER,
            "p/m.py",
            PY,
            "class Api:\n    x = 1\n\n\ndef run(a, b=\"#2\"):\n    return a\n",
            2,
        ),
        case(
            "py-real-beside",
            PY_USER,
            "p/m.py",
            PY,
            "class Api:\n    x = 1\n\n\ndef run(a):  # noqa\n    return a\n",
            2,
        ),
        case(
            "rs-before-body",
            RS_USER,
            "src/m.rs",
            RS,
            "pub fn run(a: i32, /* second */ b: i32) -> i32 {\n    a + b\n}\n",
            0,
        ),
        case(
            "rs-real-beside",
            RS_USER,
            "src/m.rs",
            RS,
            "pub fn run(a: i32, /* second */ b: i64) -> i32 {\n    a + b as i32\n}\n",
            2,
        ),
        case(
            "go-between",
            GO_USER,
            "m/m.go",
            GO,
            "package m\n\nfunc Run(a int, /* second */ b int) int {\n\treturn a + b\n}\n",
            0,
        ),
        case(
            "java-between",
            JAVA_USER,
            "p/M.java",
            JAVA,
            "package p;\n\npublic class M {\n    public int run(int a, /* second */ int b) {\n        return a + b;\n    }\n}\n",
            0,
        ),
        case(
            "lua-between",
            &[],
            "m.lua",
            "function run(a,\n  b)\n  return a\nend\n",
            "function run(a, -- first\n  b)\n  return a\nend\n",
            0,
        ),
    ]);
}

/// Of a declaration without a body the index keeps the first line: what stands below it counts as well.
#[test]
fn a_declaration_over_several_lines_is_compared_to_its_end() {
    let case = |label, around, file, old, new, code| HeadCase {
        label,
        around,
        file,
        old,
        new,
        code,
    };
    const GO_I: &[(&str, &str)] = &[
        GOMOD,
        (
            "u/u.go",
            "package u\n\nimport \"ex.com/g/m\"\n\nfunc Go(x m.M) int {\n\treturn x.Run(1, 2)\n}\n",
        ),
    ];
    head_cases(&[
        case(
            "java-one-line",
            JAVA_USER,
            "p/M.java",
            "package p;\n\npublic interface M {\n    int run(int a, int b);\n}\n",
            "package p;\n\npublic interface M {\n    int run(int a);\n}\n",
            2,
        ),
        case(
            "java-lines",
            JAVA_USER,
            "p/M.java",
            "package p;\n\npublic interface M {\n    int run(\n        int a,\n        int b\n    );\n}\n",
            "package p;\n\npublic interface M {\n    int run(\n        int a\n    );\n}\n",
            2,
        ),
        case(
            "java-lines-comment",
            JAVA_USER,
            "p/M.java",
            "package p;\n\npublic interface M {\n    int run(\n        int a,\n        int b\n    );\n}\n",
            "package p;\n\npublic interface M {\n    int run(\n        int a, // first\n        int b\n    );\n}\n",
            0,
        ),
        case(
            "go-one-line",
            GO_I,
            "m/m.go",
            "package m\n\ntype M interface {\n\tRun(a int, b int) int\n}\n",
            "package m\n\ntype M interface {\n\tRun(a int) int\n}\n",
            2,
        ),
        case(
            "go-lines",
            GO_I,
            "m/m.go",
            "package m\n\ntype M interface {\n\tRun(\n\t\ta int,\n\t\tb int,\n\t) int\n}\n",
            "package m\n\ntype M interface {\n\tRun(\n\t\ta int,\n\t) int\n}\n",
            2,
        ),
    ]);
}

/// Where the grammar names no body, an edit below the head is still none of it.
#[test]
fn an_edit_below_a_head_without_a_named_body_stays_quiet() {
    let case = |label, file, old, new| HeadCase {
        label,
        around: &[],
        file,
        old,
        new,
        code: 0,
    };
    head_cases(&[
        case(
            "go-struct",
            "m.go",
            "package m\n\ntype S struct {\n\ta int\n\tb int\n}\n",
            "package m\n\ntype S struct {\n\ta int\n\tb int\n\tc int\n}\n",
        ),
        case(
            "kotlin-fun",
            "m.kt",
            "fun run(a: Int): Int {\n    return a\n}\n",
            "fun run(a: Int): Int {\n    return a + 1\n}\n",
        ),
        case(
            "kotlin-class",
            "m.kt",
            "class S {\n    fun run(a: Int): Int {\n        return a\n    }\n}\n",
            "class S {\n    fun run(a: Int): Int {\n        return a + 1\n    }\n}\n",
        ),
        case(
            "elixir-do",
            "m.ex",
            "defmodule M do\n  def run(a) do\n    a\n  end\nend\n",
            "defmodule M do\n  def run(a) do\n    a + 1\n  end\nend\n",
        ),
        case(
            "elixir-keyword",
            "m.ex",
            "defmodule M do\n  def run(a),\n    do: a\nend\n",
            "defmodule M do\n  def run(a),\n    do: a + 1\nend\n",
        ),
        case(
            "lua-table",
            "m.lua",
            "local M = {\n  a = 1,\n}\nM.run = function(a)\n  return a\nend\nreturn M\n",
            "local M = {\n  a = 2,\n}\nM.run = function(a)\n  return a + 1\nend\nreturn M\n",
        ),
        case(
            "dart-method",
            "m.dart",
            "class S {\n  int run(int a) {\n    return a;\n  }\n}\n",
            "class S {\n  int run(int a) {\n    return a + 1;\n  }\n}\n",
        ),
        case(
            "cpp-method",
            "m.cpp",
            "class S {\n public:\n  int run(int a) {\n    return a;\n  }\n};\n",
            "class S {\n public:\n  int run(int a) {\n    return a + 1;\n  }\n};\n",
        ),
    ]);
}

const KT_USER: &[(&str, &str)] = &[(
    "p/U.kt",
    "package p\n\nfun go(): Int {\n    return run(1, 2)\n}\n",
)];

/// A Kotlin function has a body the grammar gives no name: its head ends where that begins.
#[test]
fn a_kotlin_head_over_several_lines_ends_at_its_body() {
    let kt = |params: &str, rest: &str| format!("package p\n\nfun run({params}): Int {rest}\n");
    let (one, lines) = ("a: Int, b: Int", "\n    a: Int,\n    b: Int\n");
    let (block, expression) = ("{\n    return a\n}", "= a");
    let mut bad = Vec::new();
    for (label, old, new, want) in [
        ("line-goes", kt(one, block), kt("a: Int", block), 2),
        ("goes", kt(lines, block), kt("\n    a: Int\n", block), 2),
        (
            "expression-goes",
            kt(lines, expression),
            kt("\n    a: Int\n", expression),
            2,
        ),
        (
            "type",
            kt(lines, block),
            kt("\n    a: Int,\n    b: Long\n", block),
            2,
        ),
        (
            "line-body",
            kt(one, block),
            kt(one, "{\n    return b\n}"),
            0,
        ),
        ("body", kt(lines, block), kt(lines, "{\n    return b\n}"), 0),
        (
            "line-expression-body",
            kt(one, expression),
            kt(one, "= b"),
            0,
        ),
        (
            "expression-body",
            kt(lines, expression),
            kt(lines, "= b"),
            0,
        ),
        (
            "comment",
            kt(lines, block),
            kt("\n    a: Int, // first\n    b: Int\n", block),
            0,
        ),
    ] {
        let mut base = KT_USER.to_vec();
        base.push(("p/M.kt", &old));
        let seen = blast(&format!("kotlin-{label}"), &base, &[("p/M.kt", &new)]);
        println!("GOT kotlin-{label} {} wanted {want}", seen.code);
        if seen.code != want {
            bad.push(format!(
                "{label}: {}, not {want}; {}",
                seen.code, seen.data["symbols"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// An annotation or a clause on a line of its own belongs to a declaration without a body as well.
#[test]
fn a_declaration_goes_on_below_its_first_line() {
    let java = |method: &str| format!("package p;\n\npublic interface M {{\n    {method}\n}}\n");
    let mut bad = Vec::new();
    for (label, old, new, want) in [
        (
            "annotation-line",
            java("@Deprecated\n    int run(int a, int b);"),
            java("@Deprecated\n    int run(int a);"),
            2,
        ),
        (
            "throws-line",
            java("int run(int a, int b)\n        throws RuntimeException;"),
            java("int run(int a, int b)\n        throws Exception;"),
            2,
        ),
    ] {
        let mut base = JAVA_USER.to_vec();
        base.push(("p/M.java", &old));
        let seen = blast(&format!("java-{label}"), &base, &[("p/M.java", &new)]);
        println!("GOT java-{label} {} wanted {want}", seen.code);
        if seen.code != want {
            bad.push(format!(
                "{label}: {}, not {want}; {}",
                seen.code, seen.data["symbols"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Kotlin files p/M.kt before and after, with a user in another file, and what blast must answer.
fn kotlin_cases(user: &str, cases: &[(&str, &str, &str, i32)]) {
    let mut bad = Vec::new();
    for (label, old, new, want) in cases {
        let of = |text: &str| format!("package p\n\n{text}\n");
        let (user, old, new) = (of(user), of(old), of(new));
        let seen = blast(
            &format!("kotlin-{label}"),
            &[("p/U.kt", &user), ("p/M.kt", &old)],
            &[("p/M.kt", &new)],
        );
        println!("GOT kotlin-{label} {} wanted {want}", seen.code);
        if seen.code != *want {
            bad.push(format!(
                "{label}: {}, not {want}; {}",
                seen.code, seen.data["symbols"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The head of a class holds its constructor and what it extends, on however many lines, and nothing of its body.
#[test]
fn a_kotlin_class_head_ends_at_its_body() {
    const BODY: &str = "{\n    fun f(): Int {\n        return 1\n    }\n}";
    let class = |params: &str, rest: &str| format!("class S({params}) {rest}");
    let (one, lines) = ("a: Int, b: Int", "\n    a: Int,\n    b: Int\n");
    let val = "\n    val a: Int,\n    val b: Int\n";
    let more = BODY.replace("{\n    fun", "{\n    var n = 1\n    fun");
    let cases = [
        (
            "class-line-goes",
            class(one, BODY),
            class("a: Int", BODY),
            2,
        ),
        (
            "class-goes",
            class(lines, BODY),
            class("\n    a: Int\n", BODY),
            2,
        ),
        (
            "class-val-goes",
            class(val, BODY),
            class("\n    val a: Int\n", BODY),
            2,
        ),
        (
            "class-no-body-goes",
            class(lines, ""),
            class("\n    a: Int\n", ""),
            2,
        ),
        (
            "class-body",
            class(lines, BODY),
            class(lines, &BODY.replace("return 1", "return 2")),
            0,
        ),
        (
            "class-member-comes",
            class(lines, BODY),
            class(lines, &more),
            0,
        ),
        (
            "class-comment",
            class(lines, BODY),
            class("\n    a: Int, // first\n    b: Int\n", BODY),
            0,
        ),
    ];
    let cases: Vec<_> = cases
        .iter()
        .map(|c| (c.0, c.1.as_str(), c.2.as_str(), c.3))
        .collect();
    kotlin_cases("fun go(): Any {\n    return S(1, 2)\n}", &cases);
    // an object has a head and a body as a class has
    kotlin_cases(
        "fun go(): Any {\n    return O\n}",
        &[
            (
                "object-body",
                "object O {\n    var n = 1\n}",
                "object O {\n    var n = 2\n}",
                0,
            ),
            (
                "object-supertype-goes",
                "object O :\n    A,\n    B {\n    var n = 1\n}",
                "object O :\n    A {\n    var n = 1\n}",
                2,
            ),
        ],
    );
}

/// Without a declared return type the expression decides what a caller gets: a change of it is told, or not known.
#[test]
fn a_kotlin_expression_without_a_return_type_is_not_silent() {
    kotlin_cases(
        "fun go(): Any {\n    return run(1)\n}",
        &[
            (
                "untyped-line",
                "fun run(a: Int) = a",
                "fun run(a: Int) = \"x\"",
                2,
            ),
            (
                "untyped-lines",
                "fun run(\n    a: Int\n) = a",
                "fun run(\n    a: Int\n) = \"x\"",
                1,
            ),
            (
                "untyped-moves",
                "fun run(\n    a: Int\n) = a",
                "val k = 1\n\nfun run(\n    a: Int\n) = a",
                0,
            ),
            (
                "untyped-block",
                "fun run(\n    a: Int\n) {\n    println(a)\n}",
                "fun run(\n    a: Int\n) {\n    println(a + 1)\n}",
                0,
            ),
            (
                "type-goes",
                "fun run(\n    a: Int\n): Int = a",
                "fun run(\n    a: Int\n) = a",
                1,
            ),
        ],
    );
    // the type before the dot is the receiver's; the index counts no users of such a function
    kotlin_cases(
        "fun go(): Any {\n    return \"s\".run(1)\n}",
        &[
            (
                "receiver-line",
                "fun String.run(a: Int) = a",
                "fun String.run(a: Int) = \"x\"",
                1,
            ),
            (
                "receiver-lines",
                "fun String.run(\n    a: Int\n) = a",
                "fun String.run(\n    a: Int\n) = \"x\"",
                1,
            ),
            (
                "receiver-typed-lines",
                "fun String.run(\n    a: Int\n): Int = a",
                "fun String.run(\n    a: Int\n): Int = a + 1",
                0,
            ),
        ],
    );
}

/// A type may have no body: then its head ends with it, on however many lines, and with a body it ends there.
#[test]
fn a_type_without_a_body_is_compared_to_its_end() {
    let cs = |rest: &str| format!("namespace N;\n\npublic {rest}\n");
    let scala = |rest: &str| format!("package p\n\n{rest}\n");
    let cs_user = cs("class U {\n    public object Go() {\n        return new P(1, 2);\n    }\n}");
    // the index counts no use in "new P(1, 2)"
    let scala_user = scala("class U {\n  def go(): Any = P(1, 2)\n}");
    const CS: &str = "P(\n    int A,\n    int B\n)";
    const CS_LESS: &str = "P(\n    int A\n)";
    const CS_BODY: &str = " {\n    public int C() {\n        return 1;\n    }\n}";
    const SC: &str = "P(\n  a: Int,\n  b: Int\n)";
    const SC_LESS: &str = "P(\n  a: Int\n)";
    const SC_BODY: &str = " {\n  def f(): Int = {\n    1\n  }\n}";
    let two = |s: &str| {
        s.replace("return 1", "return 2")
            .replace("    1\n", "    2\n")
    };
    // label, whether it is C#, before, after, whether the head of P changed
    let cases: Vec<(&str, bool, String, String, bool)> = vec![
        (
            "cs-record-line",
            true,
            cs("record P(int A, int B);"),
            cs("record P(int A);"),
            true,
        ),
        (
            "cs-record",
            true,
            cs(&format!("record {CS};")),
            cs(&format!("record {CS_LESS};")),
            true,
        ),
        (
            "cs-class",
            true,
            cs(&format!("class {CS};")),
            cs(&format!("class {CS_LESS};")),
            true,
        ),
        (
            "cs-struct",
            true,
            cs(&format!("struct {CS};")),
            cs(&format!("struct {CS_LESS};")),
            true,
        ),
        (
            "cs-record-with-body",
            true,
            cs(&format!("record {CS}{CS_BODY}")),
            cs(&format!("record {CS_LESS}{CS_BODY}")),
            true,
        ),
        (
            "cs-record-body",
            true,
            cs(&format!("record {CS}{CS_BODY}")),
            cs(&format!("record {CS}{}", two(CS_BODY))),
            false,
        ),
        (
            "cs-interface",
            true,
            cs("interface P :\n    IA,\n    IB;"),
            cs("interface P :\n    IA;"),
            true,
        ),
        (
            "scala-line",
            false,
            scala("case class P(a: Int, b: Int)"),
            scala("case class P(a: Int)"),
            true,
        ),
        (
            "scala-class",
            false,
            scala(&format!("case class {SC}")),
            scala(&format!("case class {SC_LESS}")),
            true,
        ),
        (
            "scala-class-with-body",
            false,
            scala(&format!("case class {SC}{SC_BODY}")),
            scala(&format!("case class {SC_LESS}{SC_BODY}")),
            true,
        ),
        (
            "scala-class-body",
            false,
            scala(&format!("case class {SC}{SC_BODY}")),
            scala(&format!("case class {SC}{}", two(SC_BODY))),
            false,
        ),
        (
            "scala-trait",
            false,
            scala("trait P\n    extends A\n    with B"),
            scala("trait P\n    extends A"),
            true,
        ),
        (
            "scala-object",
            false,
            scala("case object P\n    extends A\n    with B"),
            scala("case object P\n    extends A"),
            true,
        ),
    ];
    let mut bad = Vec::new();
    for (label, is_cs, old, new, want) in &cases {
        let (user, file) = if *is_cs {
            (("U.cs", cs_user.as_str()), "P.cs")
        } else {
            (("p/U.scala", scala_user.as_str()), "p/P.scala")
        };
        let seen = blast(
            &format!("type-{label}"),
            &[user, (file, old)],
            &[(file, new)],
        );
        let row = seen.symbol(&format!("{file}:P"));
        let told = row.contains("exported signature changed");
        println!(
            "GOT type-{label} {told} wanted {want} | exit {} | {row}",
            seen.code
        );
        if told != *want || *want != (seen.code == 2) || row.contains("is not known: what") {
            bad.push(format!("{label}: exit {}, {row}", seen.code));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Rust declarations without their semicolon, of which the index holds less than the head though they end with "}".
#[test]
fn a_rust_declaration_that_ends_like_a_function_is_read() {
    let mut bad = Vec::new();
    for (label, old, new) in [
        (
            "parameters",
            "f(\n        a: i32,\n        b: i32\n    ) -> m!{ i32 }",
            "f(\n        a: i32\n    ) -> m!{ i32 }",
        ),
        (
            "next-line",
            "f(a: i32)\n        -> m!{ i32 }",
            "f(a: i32)\n        -> m!{ i64 }",
        ),
        (
            "macro",
            "f() -> m!{ a\n        { b } }",
            "f() -> m!{ a\n        { c } }",
        ),
        (
            "char",
            "f() -> m!{ '}'\n        { b } }",
            "f() -> m!{ '}'\n        { c } }",
        ),
        (
            "array",
            "f() where X<[u8; 1 > 2],\n        { 3 }>: Fn() -> m!{ i32 }",
            "f() where X<[u8; 1 > 2],\n        { 4 }>: Fn() -> m!{ i32 }",
        ),
        (
            "constant",
            "f() where X<{ 1 > 2 },\n        { 3 }>: Fn() -> m!{ i32 }",
            "f() where X<{ 1 > 2 },\n        { 4 }>: Fn() -> m!{ i32 }",
        ),
        (
            "sign",
            "f() where X<[u8; ']' > 2],\n        { 3 }>: Fn() -> m!{ i32 }",
            "f() where X<[u8; ']' > 2],\n        { 4 }>: Fn() -> m!{ i32 }",
        ),
    ] {
        let file = |head: &str| format!("extern \"C\" {{\n    pub fn {head}\n}}\n");
        let seen = blast(
            &format!("declared-{label}"),
            &[CARGO, ("src/lib.rs", &file(old))],
            &[("src/lib.rs", &file(new))],
        );
        let row = seen.symbol("src/lib.rs:f");
        println!("GOT declared-{label} exit {} | {row}", seen.code);
        if seen.code != 1 || !row.contains("exported signature changed") {
            bad.push(format!("{label}: exit {}, {row}", seen.code));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A function that only moves is not read again: its head is complete and is shown so.
#[test]
fn a_moved_function_shows_its_head_as_it_is() {
    const RUN: &str = "pub fn run(a: i32) -> i32 {\n    a * 7\n}\n";
    let seen = blast(
        "head-moved",
        &[
            CARGO,
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", RUN),
            ("src/b.rs", ""),
        ],
        &[("src/a.rs", ""), ("src/b.rs", RUN)],
    );
    let rows = seen.data["symbols"].as_array().unwrap();
    let row = rows.iter().find(|s| s["target"] == "src/b.rs:run").unwrap();
    assert_eq!(row["change"], "moved", "{row}");
    for side in ["before", "after"] {
        assert_eq!(row["signature"][side], "pub fn run(a: i32) -> i32", "{row}");
    }
}
