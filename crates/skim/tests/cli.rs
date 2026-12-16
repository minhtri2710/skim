//! The command line of the binary: formats, exit codes, errors, install and report (test/cli.test.ts and friends).

mod support;

use serde_json::Value;
use support::{Fixture, skim, skim_env};

#[test]
fn help_and_no_command_print_usage_with_distinct_exit_codes() {
    let fx = Fixture::new("app");
    let help = skim(&fx.root, &["--help"]);
    assert_eq!(
        (
            help.code,
            help.stdout.starts_with("Usage: skim <command> [options]")
        ),
        (0, true)
    );
    let bare = skim(&fx.root, &[]);
    assert_eq!((bare.code, bare.stdout == help.stdout), (2, true));
    assert!(
        help.stdout.contains("(default 2048 brief, 6144 deep)") && help.stdout.contains("min 100")
    );
}

#[test]
fn usage_errors_exit_2_on_stderr_and_failures_of_gate_commands_exit_3() {
    let fx = Fixture::new("app");
    let unknown = skim(&fx.root, &["bogus"]);
    assert_eq!(unknown.code, 2);
    assert!(
        unknown
            .stderr
            .starts_with("skim: unknown command: bogus\nUsage: skim")
    );
    assert_eq!(skim(&fx.root, &["explore", "--depth", "x"]).code, 2);
    assert_eq!(skim(&fx.root, &["query"]).code, 2);
    assert_eq!(
        skim(&fx.root, &["explore", "--budget", "0"])
            .stderr
            .lines()
            .next(),
        Some("skim: --budget must be a positive integer")
    );
    assert_eq!(skim(&fx.root, &["outline", "nope.ts"]).code, 2);
    // outside git, blast and review cannot resolve a base: failure, not a classification
    assert_eq!(skim(&fx.root, &["blast"]).code, 3);
    assert_eq!(skim(&fx.root, &["review"]).code, 3);
    assert_eq!(skim(&fx.root, &["check", "--format", "xml"]).code, 3);
}

#[test]
fn json_output_is_the_envelope_and_budget_compacts_it() {
    let fx = Fixture::new("app");
    let r = skim(&fx.root, &["overview", "--json"]);
    assert_eq!(r.code, 0);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    for key in ["title", "confidence", "caveats", "next", "data"] {
        assert!(v.get(key).is_some(), "envelope has {key}");
    }
    let small = skim(&fx.root, &["explore", "--budget", "120"]);
    let full = skim(&fx.root, &["explore"]);
    assert!(small.stdout.len() < full.stdout.len());
}

#[test]
fn check_exits_1_with_open_errors_and_sarif_is_valid_json() {
    let fx = Fixture::new("app");
    let r = skim(&fx.root, &["check"]);
    assert_eq!(r.code, 1);
    assert!(
        r.stdout
            .starts_with("# check: 4 findings (3 error, 1 warning, 0 note)")
    );
    let sarif = skim(&fx.root, &["check", "--format", "sarif"]);
    assert_eq!(sarif.code, 1);
    let v: Value = serde_json::from_str(&sarif.stdout).unwrap();
    assert_eq!(v["version"], "2.1.0");
    assert_eq!(v["runs"][0]["results"].as_array().unwrap().len(), 4);
}

#[test]
fn a_query_without_a_path_and_a_discover_without_hits_exit_1() {
    let fx = Fixture::new("app");
    assert_eq!(skim(&fx.root, &["discover", "zzzzqqqq"]).code, 1);
    assert_eq!(skim(&fx.root, &["discover", "saveOrder"]).code, 0);
}

#[test]
fn graph_dot_prints_the_bare_diagram_and_json_a_packet() {
    let fx = Fixture::new("app");
    let dot = skim(&fx.root, &["graph", "--format", "dot"]);
    assert!(dot.stdout.starts_with("digraph"));
    let json = skim(&fx.root, &["graph", "--format", "json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&json.stdout).unwrap()["data"]["level"],
        "module"
    );
}

#[test]
fn blast_review_and_ci_gate_on_a_committed_change() {
    let fx = Fixture::new("app");
    fx.commit_all();
    assert!(
        skim(&fx.root, &["blast", "--base", "HEAD"])
            .stdout
            .lines()
            .next()
            .unwrap()
            .contains("SAFE")
    );
    let db = fx.root.join("src/db.ts");
    let text = std::fs::read_to_string(&db).unwrap();
    std::fs::write(&db, text.replace("saveOrder(", "saveOrderRenamed(")).unwrap();
    let blast = skim(&fx.root, &["blast", "--base", "HEAD"]);
    assert_eq!(
        blast.code, 2,
        "a renamed exported symbol with users in other files is BREAKING: {}",
        blast.stdout
    );
    let review = skim(&fx.root, &["review", "--format", "markdown"]);
    assert!(review.code >= 2);
    assert!(
        review
            .stdout
            .starts_with("### review of the working tree against")
    );
    let sarif = fx.root.join("out/new.sarif");
    let ci = skim_env(
        &fx.root,
        &[
            "ci",
            "--base",
            "HEAD",
            "--sarif",
            sarif.to_str().unwrap(),
            "--format",
            "markdown",
        ],
        &[(
            "GITHUB_STEP_SUMMARY",
            fx.root.join("summary.md").to_str().unwrap(),
        )],
    );
    assert_eq!(ci.code, 2);
    assert!(ci.stdout.starts_with("## skim: BREAKING"));
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&sarif).unwrap()).unwrap()["version"],
        "2.1.0"
    );
    assert!(
        std::fs::read_to_string(fx.root.join("summary.md"))
            .unwrap()
            .starts_with("## skim: BREAKING")
    );
}

#[test]
fn report_writes_one_self_contained_page_with_a_default_location_inside_skim() {
    let fx = Fixture::new("app");
    let r = skim(&fx.root, &["report"]);
    assert_eq!(r.code, 0);
    let page = std::fs::read_to_string(fx.root.join(".skim/report.html")).unwrap();
    assert!(r.stdout.trim_end().ends_with(".skim/report.html"));
    assert!(
        page.starts_with("<!doctype html>")
            && page.contains("Content-Security-Policy")
            && page.contains("id=\"skim-data\"")
    );
    assert!(
        !page.contains("http://")
            || page.matches("http://").count()
                == page.matches("http://www.w3.org/2000/svg").count()
                    + page.matches("http://json-schema.org").count()
    );
    // deterministic: the same index gives the same page
    let again = skim(&fx.root, &["report", "--out", "second.html"]);
    assert_eq!(again.code, 0);
    assert_eq!(
        std::fs::read_to_string(fx.root.join("second.html")).unwrap(),
        page
    );
}

#[test]
fn install_and_uninstall_round_trip_without_touching_other_bytes() {
    let fx = Fixture::new("app");
    let cfg = fx.root.join(".mcp.json");
    std::fs::write(
        &cfg,
        "{\n    \"mcpServers\": {\n        \"other\": { \"command\": \"x\" }\n    }\n}\n",
    )
    .unwrap();
    let env = [("HOME", fx.path())];
    let dry = skim_env(
        &fx.root,
        &["install", "--target", "claude-code", "--dry-run"],
        &env,
    );
    assert!(
        dry.stdout
            .starts_with("planned changes (dry run, nothing written):")
            && !fx.root.join(".mcp.json.skim-bak").exists()
    );
    let done = skim_env(&fx.root, &["install", "--target", "claude-code"], &env);
    assert_eq!(done.code, 0);
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(after["mcpServers"]["skim"]["args"][0], "mcp");
    assert!(after["mcpServers"]["other"].is_object());
    assert!(fx.root.join(".mcp.json.skim-bak").exists());
    skim_env(&fx.root, &["uninstall", "--target", "claude-code"], &env);
    let restored: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        restored,
        serde_json::json!({"mcpServers": {"other": {"command": "x"}}})
    );
    let bad = skim_env(&fx.root, &["install", "--target", "nope"], &env);
    assert_eq!(bad.code, 2);
}

#[test]
fn install_refuses_a_json_file_with_comments_and_exits_1() {
    let fx = Fixture::new("app");
    std::fs::write(
        fx.root.join(".mcp.json"),
        "{\n  // mine\n  \"mcpServers\": {}\n}\n",
    )
    .unwrap();
    let r = skim_env(
        &fx.root,
        &["install", "--target", "claude-code"],
        &[("HOME", fx.path())],
    );
    assert_eq!(r.code, 1);
    assert!(r.stdout.contains("refused") && r.stdout.contains("add this by hand:"));
    assert_eq!(
        std::fs::read_to_string(fx.root.join(".mcp.json")).unwrap(),
        "{\n  // mine\n  \"mcpServers\": {}\n}\n"
    );
}

#[test]
fn watch_reindexes_a_changed_file_and_stops_when_stdin_ends() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let fx = Fixture::new("app");
    let mut child = Command::new(support::BIN)
        .args(["watch", "--interval", "100", "--root", fx.path()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    let mut wait_for = |needle: &str| loop {
        line.clear();
        assert!(
            stderr.read_line(&mut line).unwrap() > 0,
            "watch ended before logging {needle:?}"
        );
        if line.contains(needle) {
            return line.clone();
        }
    };
    assert!(wait_for("watching").contains("every 100 ms"));
    wait_for("reindexed");
    std::fs::write(fx.root.join("src/extra.ts"), "export const extra = 1;\n").unwrap();
    assert!(wait_for("re-extracted").contains("1 re-extracted (src/extra.ts)"));
    drop(child.stdin.take());
    assert!(wait_for("stopped").contains("stopped"));
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn interval_needs_watch_and_has_a_floor() {
    let fx = Fixture::new("app");
    assert_eq!(skim(&fx.root, &["mcp", "--interval", "200"]).code, 2);
    let low = skim(&fx.root, &["watch", "--interval", "50"]);
    assert_eq!(
        (low.code, low.stderr.lines().next()),
        (2, Some("skim: --interval must be at least 100 ms"))
    );
}

/// A hole in an array destructuring of a callback parameter ([, v]) parses as a nameless binding element; the taint
/// walk of tainted data through the callback skips it like a hole instead of panicking.
#[test]
fn check_survives_array_holes_in_callbacks_over_tainted_data() {
    let fx = Fixture::new("app");
    std::fs::write(
        fx.root.join("src/holes.ts"),
        r#"import express from "express";
const app = express();
app.get("/x", (req, res) => {
  const entries = Object.entries(req.query as Record<string, string>)
    .filter(([, v]) => v !== undefined)
    .map(([k, v]) => k + v);
  res.send(entries.join(","));
});
"#,
    )
    .unwrap();
    let r = skim(&fx.root, &["check", "--json"]);
    assert!(!r.stderr.contains("panicked"), "{}", r.stderr);
    assert!(
        r.code <= 1,
        "check exits 0 or 1, got {}: {}",
        r.code,
        r.stderr
    );
}

#[test]
fn export_writes_a_deterministic_scip_file_and_needs_the_format() {
    let fx = Fixture::new("app");
    let bad = skim(&fx.root, &["export"]);
    assert_eq!(bad.code, 2);
    let first = skim(&fx.root, &["export", "--format", "scip"]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert!(first.stdout.trim_end().ends_with(".skim/index.scip"));
    let bytes = std::fs::read(fx.root.join(".skim/index.scip")).unwrap();
    // metadata (field 1) comes first, then the documents (field 2)
    assert_eq!(bytes[0], 0x0a);
    assert!(bytes.windows(4).any(|w| w == b"skim"));
    let again = skim(
        &fx.root,
        &["export", "--format", "scip", "--out", "second.scip"],
    );
    assert_eq!(again.code, 0);
    assert_eq!(std::fs::read(fx.root.join("second.scip")).unwrap(), bytes);
}
