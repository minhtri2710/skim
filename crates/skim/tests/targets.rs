//! One target syntax for every command and MCP tool: canonical targets round-trip, and short forms (a file, a unique
//! name or qualified name, a file and a short name) resolve only when they name exactly one symbol. Java overloads,
//! names shared across files and Unicode names are never guessed: the error lists each canonical target. Help is per
//! command and bounded; usage errors print the command's help, not the whole manual.

mod support;

use std::path::Path;

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{Mcp, skim, write_file};

const CALC: &str = "package app;\n\npublic class Calc {\n    public int add(int a, int b) {\n        return a + b;\n    }\n\n    public double add(double a, double b) {\n        return a + b;\n    }\n\n    public int add(int a, int b, int c) {\n        return add(add(a, b), c);\n    }\n\n    public int use() {\n        return add(1, 2) + (int) add(1.0, 2.0);\n    }\n}\n";

/// The fixture repository; label is unique per test (TmpDir directories are per label and process).
fn repo(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    write_file(&root, "src/main/java/app/Calc.java", CALC);
    write_file(
        &root,
        "src/main/java/app/Other.java",
        "package app;\n\npublic class Other {\n    public int add(int a, int b) {\n        return a - b;\n    }\n}\n",
    );
    write_file(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true}}\n",
    );
    write_file(
        &root,
        "ts/a.ts",
        "export function größe(n: number): number {\n  return n * 2;\n}\nexport class Svc {\n  run(): number {\n    return größe(1);\n  }\n}\nexport function dup(): number {\n  return 1;\n}\n",
    );
    write_file(
        &root,
        "ts/b.ts",
        "export function dup(): number {\n  return 2;\n}\n",
    );
    write_file(
        &root,
        "py/a.py",
        "class A:\n    class B:\n        def m(self):\n            return 1\n\ndef m():\n    return 2\n",
    );
    let indexed = skim(&root, &["index"]);
    assert_eq!(indexed.code, 0, "{}{}", indexed.stdout, indexed.stderr);
    root
}

fn title(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut all = args.to_vec();
    all.push("--json");
    let r = skim(root, &all);
    if r.code != 0 {
        return Err(r.stderr);
    }
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    Ok(v["title"].as_str().unwrap().to_string())
}

const OVERLOADS: &str = "pass one of src/main/java/app/Calc.java:Calc.add (method, lines 4-6: public int add(int a, int b)), src/main/java/app/Calc.java:Calc.add@8 (method, lines 8-10: public double add(double a, double b)), src/main/java/app/Calc.java:Calc.add@12 (method, lines 12-14: public int add(int a, int b, int c))";

#[test]
fn canonical_targets_round_trip_and_short_forms_resolve_only_when_unique() {
    let root = repo("targets-cli");
    // every canonical target an output prints resolves to itself, in each command that takes one
    for t in [
        "src/main/java/app/Calc.java:Calc.add",
        "src/main/java/app/Calc.java:Calc.add@8",
        "src/main/java/app/Calc.java:Calc.add@12",
        "ts/a.ts:größe",
        "ts/a.ts:Svc.run",
        "ts/b.ts:dup",
    ] {
        assert_eq!(
            title(&root, &["context", t]).unwrap(),
            format!("context of {t}")
        );
        assert_eq!(
            title(&root, &["query", "callers", t]).unwrap(),
            format!("callers of {t} (depth 1)")
        );
        assert!(
            title(&root, &["refs", t])
                .unwrap()
                .starts_with(&format!("references to {t}"))
        );
        assert!(title(&root, &["slice", t]).unwrap().contains(t), "{t}");
    }
    // a line inside an overload is that overload; a range keeps its lines
    assert_eq!(
        title(&root, &["context", "src/main/java/app/Calc.java:9"]).unwrap(),
        "context of src/main/java/app/Calc.java:Calc.add@8"
    );
    // short forms naming exactly one symbol
    for (short, canonical) in [
        ("Other.add", "src/main/java/app/Other.java:Other.add"),
        ("größe", "ts/a.ts:größe"),
        ("Svc.run", "ts/a.ts:Svc.run"),
        ("ts/a.ts:run", "ts/a.ts:Svc.run"),
        ("py/a.py:B.m", "py/a.py:A.B.m"),
        ("ts/a.ts", "ts/a.ts:<module>"),
        ("./ts/b.ts", "ts/b.ts:<module>"),
    ] {
        assert_eq!(
            title(&root, &["context", short]).unwrap(),
            format!("context of {canonical}"),
            "{short}"
        );
    }
    assert_eq!(
        title(&root, &["query", "path", "Svc.run", "größe"]).unwrap(),
        "call path ts/a.ts:Svc.run -> ts/a.ts:größe"
    );
    assert!(
        title(&root, &["compare", "Other.add", "ts/b.ts:dup"]).is_ok(),
        "compare takes short forms too"
    );
    let abs = format!("{}/ts/a.ts:Svc.run", root.display());
    assert_eq!(
        title(&root, &["context", &abs]).unwrap(),
        "context of ts/a.ts:Svc.run"
    );
    // several matches: nothing is chosen, every canonical target is listed with what tells them apart
    for (t, what) in [
        ("Calc.add", "\"Calc.add\" names 3 symbols"),
        (
            "src/main/java/app/Calc.java:add",
            "\"add\" in src/main/java/app/Calc.java names 3 symbols",
        ),
    ] {
        let e = title(&root, &["context", t]).unwrap_err();
        assert_eq!(
            e,
            format!("skim: {what}, none is chosen: {OVERLOADS}\n"),
            "{t}"
        );
    }
    let e = title(&root, &["refs", "add"]).unwrap_err();
    assert!(
        e.starts_with("skim: \"add\" names 4 symbols, none is chosen: pass one of "),
        "{e}"
    );
    assert!(
        e.contains("src/main/java/app/Other.java:Other.add (method, lines 4-6"),
        "{e}"
    );
    let e = title(&root, &["slice", "dup"]).unwrap_err();
    assert_eq!(
        e,
        "skim: \"dup\" names 2 symbols, none is chosen: pass one of ts/a.ts:dup (function, lines 9-11: () => number), ts/b.ts:dup (function, lines 1-3: () => number)\n"
    );
    // nothing by that name: similar ones are offered; nothing similar: the syntax
    let e = title(&root, &["context", "grö"]).unwrap_err();
    assert!(
        e.contains("no symbol is named \"grö\"; similar: ts/a.ts:größe"),
        "{e}"
    );
    assert_eq!(
        title(&root, &["context", "qqzz"]).unwrap_err(),
        "skim: invalid target \"qqzz\": expected <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>\n"
    );
    assert_eq!(
        title(&root, &["context", "ts/nope.ts"]).unwrap_err(),
        "skim: \"ts/nope.ts\" is not an indexed source file\n"
    );
    assert_eq!(skim(&root, &["context", "Calc.add"]).code, 2);
}

#[test]
fn mcp_tools_resolve_the_same_targets_and_list_the_same_ambiguity() {
    let root = repo("targets-mcp");
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let ok = |mcp: &mut Mcp, tool: &str, args: Value| -> String {
        let a = mcp.call(tool, args.clone());
        assert!(!Mcp::is_error(&a), "{tool} {args}: {}", Mcp::text(&a));
        Mcp::text(&a)
    };
    assert!(
        ok(&mut mcp, "skim_context", json!({"target": "größe"}))
            .starts_with("# context of ts/a.ts:größe")
    );
    assert!(
        ok(
            &mut mcp,
            "skim_refs",
            json!({"target": "src/main/java/app/Calc.java:Calc.add@8"})
        )
        .starts_with("# references to src/main/java/app/Calc.java:Calc.add@8")
    );
    assert!(
        ok(
            &mut mcp,
            "skim_trace",
            json!({"mode": "path", "target": "Svc.run", "to": "größe"})
        )
        .starts_with("# call path ts/a.ts:Svc.run -> ts/a.ts:größe")
    );
    assert!(
        ok(&mut mcp, "skim_slice", json!({"target": "Other.add"}))
            .contains("src/main/java/app/Other.java:Other.add")
    );
    assert!(
        ok(&mut mcp, "skim_show", json!({"targets": "ts/a.ts:run"}))
            .contains("ts/a.ts:Svc.run [symbol method] lines 5-7")
    );
    // explore keeps its own reading of a shared name: a list of targets, none chosen
    assert!(
        ok(&mut mcp, "skim_explore", json!({"query": "dup"})).contains("\"dup\" names 2 symbols")
    );
    let a = mcp.call("skim_context", json!({"target": "Calc.add"}));
    assert!(Mcp::is_error(&a));
    assert_eq!(
        Mcp::text(&a),
        format!("error: \"Calc.add\" names 3 symbols, none is chosen: {OVERLOADS}")
    );
    mcp.finish();
}

#[test]
fn help_is_per_command_bounded_and_usage_errors_point_to_it() {
    let root = repo("targets-help");
    let all = skim(&root, &["--help"]);
    assert_eq!(all.code, 0);
    let ctx = skim(&root, &["context", "--help"]);
    assert_eq!(ctx.code, 0);
    assert!(
        ctx.stdout
            .starts_with("Usage: skim context [options]\n\n  context <target>"),
        "{}",
        ctx.stdout
    );
    assert!(ctx.stdout.contains("\nTargets: ") && ctx.stdout.contains("\nGlobal options:"));
    assert!(!ctx.stdout.contains("  refs "), "{}", ctx.stdout);
    assert!(
        ctx.stdout.len() * 10 < all.stdout.len(),
        "{} vs {}",
        ctx.stdout.len(),
        all.stdout.len()
    );
    let radar = skim(&root, &["radar", "--help"]).stdout;
    assert!(radar.contains("\n  radar change ") && radar.contains("\n  radar [outliers"));
    // a usage error: the message, then only that command's help
    let e = skim(&root, &["refs"]);
    assert_eq!(e.code, 2);
    assert!(
        e.stderr.starts_with(
            "skim: refs takes exactly one target\nUsage: skim refs [options]\n\n  refs <target>"
        ),
        "{}",
        e.stderr
    );
    assert!(e.stderr.len() * 10 < all.stdout.len(), "{}", e.stderr.len());
    // an unknown command: the closest one and the command names, still bounded
    let u = skim(&root, &["contxt", "x"]);
    assert_eq!(u.code, 2);
    assert!(u.stderr.starts_with("skim: unknown command: contxt\nUsage: skim <command> [options]\nDid you mean: skim context\nCommands: index, explore,"), "{}", u.stderr);
    assert!(u.stderr.len() * 5 < all.stdout.len());
    assert_eq!(skim(&root, &["contxt", "--help"]).code, 2);
}
