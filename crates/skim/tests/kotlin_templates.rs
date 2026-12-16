//! Kotlin string templates through the CLI: one reading of a string's spans feeds taint, slices and SQL effects, so an
//! interpolated name is a flow while an escaped dollar is text.

mod support;

use std::path::Path;

use skim::tmpdir::TmpDir;
use support::skim;

const SRC: &str = r#"package shop

import java.sql.Connection
import org.springframework.web.bind.annotation.RequestParam

class Q(private val conn: Connection) {
    fun live(@RequestParam name: String) {
        val s = "SELECT * FROM u WHERE n = '$name'"
        conn.createStatement().executeQuery(s)
    }

    fun escaped(@RequestParam name: String) {
        val s = "SELECT * FROM u WHERE n = '\$name'"
        conn.createStatement().executeQuery(s)
    }

    fun raw(@RequestParam name: String) {
        val s = """SELECT * FROM u WHERE n = '$name'"""
        conn.createStatement().executeQuery(s)
    }

    fun braced(@RequestParam name: String) {
        val s = "SELECT * FROM u WHERE n = '${name}'"
        conn.createStatement().executeQuery(s)
    }

    fun wide(@RequestParam name: String) {
        val s = "SELECT '😀é' FROM u WHERE n = '$name'"
        conn.createStatement().executeQuery(s)
    }

    fun concat(@RequestParam id: String) {
        conn.createStatement().executeQuery("SELECT 1 FROM orders WHERE u = " + id)
    }
}
"#;

fn out(root: &Path, args: &[&str]) -> String {
    let run = skim(root, args);
    assert_eq!(run.code, 0, "{args:?}: {}", run.stderr);
    run.stdout
}

fn project(label: &str) -> TmpDir {
    let root = TmpDir::canonical(&format!("kotlin-templates-{label}"));
    let file = root.join("kt/src/main/kotlin/shop/Q.kt");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, SRC).unwrap();
    out(&root, &["index", "."]);
    root
}

fn line_of(needle: &str) -> usize {
    SRC.lines().position(|l| l.contains(needle)).unwrap() + 1
}

#[test]
fn an_interpolated_name_reaches_the_sql_sink_and_an_escaped_dollar_does_not() {
    let root = project("taint");
    // check exits 1 when it reports findings
    let run = skim(&root, &["check", "--format", "text"]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    let check = run.stdout;
    let mut got: Vec<usize> = check
        .lines()
        .filter(|l| l.starts_with("## error taint:sql-injection"))
        .map(|l| l.rsplit(':').next().unwrap().parse().unwrap())
        .collect();
    got.sort();
    // live, raw, braced, wide and the concatenation reach the sink; the escaped dollar is text and does not
    let mut want: Vec<usize> = ["fun live", "fun raw", "fun braced", "fun wide"]
        .iter()
        .map(|f| line_of(f) + 2)
        .collect();
    want.push(line_of("fun concat") + 1);
    want.sort();
    assert_eq!(got, want, "{check}");
}

#[test]
fn a_template_name_is_a_data_dependency_of_the_statement_slice() {
    let root = project("slice");
    let at = |f: &str| format!("kt/src/main/kotlin/shop/Q.kt:{}", line_of(f) + 2);
    let live = out(&root, &["slice", &at("fun live"), "--intra"]);
    for want in [
        "[param] fun live(",
        "[data] val s = ",
        "[sink] conn.createStatement()",
    ] {
        assert!(
            live.contains(want),
            "{want}
{live}"
        );
    }
    // an escaped dollar reads no variable, so the parameter is not in the slice
    let escaped = out(&root, &["slice", &at("fun escaped"), "--intra"]);
    assert!(!escaped.contains("[param]"), "{escaped}");
}

#[test]
fn string_concatenation_classifies_by_its_static_prefix() {
    let root = project("effects");
    let ctx = out(&root, &["context", "kt/src/main/kotlin/shop/Q.kt:Q.concat"]);
    assert!(ctx.contains("db-read select orders"), "{ctx}");
}
