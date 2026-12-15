//! compile_commands.json: include directories and -D/-U macros steer C and C++ resolution without running anything;
//! missing, malformed or ambiguous databases leave names unresolved with a caveat.

mod support;

use std::path::{Path, PathBuf};

use support::skim;

const MAIN: &str = "#include \"api.h\"
#ifdef FEATURE
#include \"on.h\"
int enabled(void) { return on(); }
#else
#include \"off.h\"
int disabled(void) { return off(); }
#endif
int main(void) { return api(); }
";

fn project(name: &str, db: Option<&str>) -> PathBuf {
    let root = std::env::temp_dir().join(format!("skim-cdb-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let files = [
        ("src/main.c", MAIN),
        ("inc/api.h", "int api(void);\n"),
        ("alt/api.h", "int api(void);\n"),
        ("inc/on.h", "int on(void);\n"),
        ("inc/off.h", "int off(void);\n"),
    ];
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let root = std::fs::canonicalize(&root).unwrap();
    if let Some(db) = db {
        std::fs::write(
            root.join("compile_commands.json"),
            db.replace("ROOT", root.to_str().unwrap()),
        )
        .unwrap();
    }
    root
}

fn out(root: &Path, args: &[&str]) -> String {
    let run = skim(root, args);
    assert_eq!(run.code, 0, "{args:?}: {}", run.stderr);
    format!("{}{}", run.stdout, run.stderr)
}

fn deps(root: &Path) -> String {
    out(root, &["index"]);
    out(root, &["deps", "src/main.c"])
}

const COMMAND_DB: &str = r#"[{"directory": "ROOT", "file": "src/main.c",
  "command": "cc -I inc -isystem 'inc' -DFEATURE=1 -c src/main.c"}]"#;
const ARGS_DB: &str = r#"[{"directory": "ROOT", "file": "ROOT/src/main.c",
  "arguments": ["cc", "-Iinc", "-UFEATURE", "-c", "src/main.c"]}]"#;

#[test]
fn include_directories_pick_the_header_that_suffix_matching_cannot() {
    let without = deps(&project("plain", None));
    assert!(
        without.contains("inc/api.h") && without.contains("alt/api.h"),
        "{without}"
    );
    let with = deps(&project("dirs", Some(COMMAND_DB)));
    assert!(with.contains("inc/api.h"), "{with}");
    assert!(!with.contains("alt/api.h"), "{with}");
}

#[test]
fn defines_choose_the_compiled_branch() {
    let on = deps(&project("on", Some(COMMAND_DB)));
    assert!(on.contains("inc/on.h"), "{on}");
    assert!(!on.contains("inc/off.h"), "{on}");
    let off = deps(&project("off", Some(ARGS_DB)));
    assert!(off.contains("inc/off.h"), "{off}");
    assert!(!off.contains("inc/on.h"), "{off}");
    let unknown = deps(&project("unknown", None));
    assert!(
        unknown.contains("inc/on.h") && unknown.contains("inc/off.h"),
        "{unknown}"
    );
}

#[test]
fn flags_that_differ_between_entries_are_not_used() {
    let db = r#"[{"directory": "ROOT", "file": "src/main.c", "arguments": ["cc", "-DFEATURE", "src/main.c"]},
      {"directory": "ROOT", "file": "src/main.c", "arguments": ["cc", "src/main.c"]}]"#;
    let root = project("differ", Some(db));
    let report = out(&root, &["index"]);
    assert!(report.contains("different flags"), "{report}");
    let text = out(&root, &["deps", "src/main.c"]);
    assert!(
        text.contains("inc/on.h") && text.contains("inc/off.h"),
        "{text}"
    );
}

#[test]
fn malformed_databases_are_caveats_not_failures() {
    for (name, db, caveat) in [
        ("json", "[{not json", "not valid JSON"),
        ("shape", r#"{"a": 1}"#, "not a list"),
        (
            "entry",
            r#"[1, {"directory": "ROOT"}, {"directory": "ROOT", "file": "src/main.c"}]"#,
            "lacks directory or file",
        ),
        (
            "resp",
            r#"[{"directory": "ROOT", "file": "src/main.c", "arguments": ["cc", "@flags.rsp"]}]"#,
            "response files",
        ),
    ] {
        let root = project(name, Some(db));
        let report = out(&root, &["index"]);
        assert!(report.contains(caveat), "{name}: {report}");
        let text = out(&root, &["deps", "src/main.c"]);
        assert!(
            text.contains("inc/on.h") && text.contains("inc/off.h"),
            "{name}: {text}"
        );
    }
}

#[test]
fn changing_the_database_reextracts_files() {
    let root = project("invalidate", Some(COMMAND_DB));
    out(&root, &["index"]);
    let again = out(&root, &["index"]);
    assert!(!again.contains("src/main.c"), "{again}");
    std::fs::write(
        root.join("compile_commands.json"),
        ARGS_DB.replace("ROOT", root.to_str().unwrap()),
    )
    .unwrap();
    out(&root, &["index"]);
    let text = out(&root, &["deps", "src/main.c"]);
    assert!(
        text.contains("inc/off.h") && !text.contains("inc/on.h"),
        "{text}"
    );
}
