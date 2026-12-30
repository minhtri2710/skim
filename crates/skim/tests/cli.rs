//! The command line of the binary: formats, exit codes, errors, install and report (test/cli.test.ts and friends).

mod support;

use serde_json::Value;
use support::{Fixture, age_index, skim, skim_env, write_file};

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
fn version_and_help_answer_without_touching_the_project() {
    let fx = Fixture::new("app");
    let version = skim(&fx.root, &["--version"]);
    assert_eq!(
        (version.code, version.stdout.as_str()),
        (0, concat!("skim ", env!("CARGO_PKG_VERSION"), "\n"))
    );
    let all = skim(&fx.root, &["--help"]);
    let help = skim(&fx.root, &["help"]);
    assert_eq!((help.code, &help.stdout), (0, &all.stdout));
    let ctx = skim(&fx.root, &["context", "--help"]);
    let help_ctx = skim(&fx.root, &["help", "context"]);
    assert_eq!((help_ctx.code, &help_ctx.stdout), (0, &ctx.stdout));
    let unknown = skim(&fx.root, &["help", "contxt"]);
    assert_eq!(unknown.code, 2);
    assert!(unknown.stdout.is_empty());
    assert!(unknown.stderr.starts_with(
        "skim: unknown command: contxt\nUsage: skim <command> [options]\nDid you mean: skim context\n"
    ));
    // malformed metadata calls fail with exit 2 and never run the command
    for args in [
        &["help", "context", "refs"][..],
        &["help", "--json"],
        &["--version=1"],
        &["--version", "--json"],
        &["--version", "index"],
        &["install", "--version"],
    ] {
        let r = skim(&fx.root, args);
        assert_eq!((r.code, r.stdout.is_empty()), (2, true), "{args:?}");
    }
    assert!(!fx.root.join(".skim").exists() && !fx.root.join(".mcp.json").exists());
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
fn a_flag_the_command_does_not_take_is_a_usage_error() {
    let fx = Fixture::new("app");
    for (args, code, flag) in [
        (&["check", "--no-such-flag"][..], 3, "no-such-flag"),
        (&["check", "--no-such-flag=1"], 3, "no-such-flag"),
        (&["index", "--quiet"], 2, "quiet"),
        // known to another command only
        (&["review", "--base", "HEAD~1"], 3, "base"),
        (&["ci", "--new-since", "HEAD~1"], 3, "new-since"),
        (&["outline", "src/db.ts", "--regex"], 2, "regex"),
        (
            &["query", "symbol", "saveOrder", "--max-tokens", "5"],
            2,
            "max-tokens",
        ),
    ] {
        let r = skim(&fx.root, args);
        assert_eq!((r.code, r.stdout.as_str()), (code, ""), "{args:?}");
        let want = format!(
            "skim: {} has no option --{flag}\nUsage: skim {} [options]\n",
            args[0], args[0]
        );
        assert!(r.stderr.starts_with(&want), "{args:?}: {}", r.stderr);
    }
    assert!(!fx.root.join(".skim").exists(), "refused before indexing");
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

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

#[test]
fn a_project_install_refuses_a_path_that_a_link_leads_out_of_the_project() {
    use std::os::unix::fs::symlink;
    let (fx, outside) = (Fixture::new("app"), Fixture::new("app"));
    std::fs::write(outside.root.join("notes.md"), "private\n").unwrap();
    symlink(&outside.root, fx.root.join(".cursor")).unwrap();
    symlink(outside.root.join("notes.md"), fx.root.join("AGENTS.md")).unwrap();
    symlink(outside.root.join("missing.md"), fx.root.join(".mcp.json")).unwrap();
    let before = (names(&fx.root), names(&outside.root));
    let r = skim_env(
        &fx.root,
        &["install", "--target", "cursor,claude-code"],
        &[("HOME", fx.path())],
    );
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.stdout.matches("  refused ").count(), 3, "{}", r.stdout);
    assert!(r.stdout.contains("outside the project"), "{}", r.stdout);
    assert_eq!((names(&fx.root), names(&outside.root)), before);
    assert!(fx.root.join("AGENTS.md").is_symlink() && fx.root.join(".mcp.json").is_symlink());
    assert_eq!(
        std::fs::read_to_string(outside.root.join("notes.md")).unwrap(),
        "private\n"
    );
}

/// skim with HOME at root; killed, failing the test, when it still runs after a time no install takes.
fn skim_in_time(root: &std::path::Path, args: &[&str]) -> support::Run {
    use std::process::{Command, Stdio};
    let mut child = Command::new(support::BIN)
        .args(args)
        .arg("--root")
        .arg(root)
        .env("HOME", root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > std::time::Duration::from_secs(20) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("skim {args:?} hangs");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    support::Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

fn mkfifo(path: &std::path::Path) {
    let done = std::process::Command::new("mkfifo").arg(path).status();
    assert!(done.unwrap().success());
}

/// The dry run and the real run refuse file for the reason, and both handle .mcp.json, the other target, the same way.
fn refused_beside_another_target(fx: &Fixture, file: &str, reason: &str) {
    for args in [
        &["install", "--target", "cursor,claude-code", "--dry-run"][..],
        &["install", "--target", "cursor,claude-code"],
    ] {
        let r = skim_in_time(&fx.root, args);
        assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
        assert_eq!(r.stdout.matches("  refused ").count(), 1, "{}", r.stdout);
        assert!(
            r.stdout
                .contains(&format!("  refused   {}/{file}", fx.path())),
            "{}",
            r.stdout
        );
        assert!(r.stdout.contains(reason), "{}", r.stdout);
        assert!(r.stdout.contains("  create "), "{}", r.stdout);
    }
    assert!(fx.root.join(".mcp.json").exists());
}

#[test]
fn install_refuses_a_link_to_a_fifo_outside_the_project_without_opening_it() {
    let (fx, outside) = (Fixture::new("app"), Fixture::new("app"));
    mkfifo(&outside.root.join("pipe"));
    std::os::unix::fs::symlink(outside.root.join("pipe"), fx.root.join("AGENTS.md")).unwrap();
    refused_beside_another_target(&fx, "AGENTS.md", "outside the project");
}

#[test]
fn install_refuses_a_fifo_inside_the_project_without_opening_it() {
    let fx = Fixture::new("app");
    std::fs::create_dir(fx.root.join(".cursor")).unwrap();
    mkfifo(&fx.root.join(".cursor/mcp.json"));
    refused_beside_another_target(&fx, ".cursor/mcp.json", "is not a regular file");
}

#[test]
fn install_refuses_a_link_to_a_file_outside_the_project_that_is_no_text() {
    let (fx, outside) = (Fixture::new("app"), Fixture::new("app"));
    std::fs::write(outside.root.join("mcp.json"), b"\xff\xfe").unwrap();
    std::os::unix::fs::symlink(&outside.root, fx.root.join(".cursor")).unwrap();
    refused_beside_another_target(&fx, ".cursor/mcp.json", "outside the project");
}

#[test]
fn uninstall_refuses_a_linked_file_outside_the_project_and_says_it_was_not_read() {
    let (fx, outside) = (Fixture::new("app"), Fixture::new("app"));
    let target = outside.root.join("AGENTS.md");
    std::fs::write(&target, "# rules\n").unwrap();
    assert_eq!(
        skim_in_time(&fx.root, &["install", "--target", "claude-code"]).code,
        0
    );
    std::os::unix::fs::symlink(&target, fx.root.join("AGENTS.md")).unwrap();
    for args in [
        &["uninstall", "--target", "claude-code", "--dry-run"][..],
        &["uninstall", "--target", "claude-code"],
    ] {
        let r = skim_in_time(&fx.root, args);
        assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
        assert_eq!(r.stdout.matches("  refused ").count(), 1, "{}", r.stdout);
        assert!(r.stdout.contains("did not look into"), "{}", r.stdout);
        assert!(r.stdout.contains("  delete "), "{}", r.stdout);
    }
    assert!(!fx.root.join(".mcp.json").exists());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "# rules\n");
}

#[test]
fn a_linked_file_is_edited_at_its_target_and_stays_a_link() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new("app");
    let env = [("HOME", fx.path())];
    // two instruction files that are one: edited once
    std::fs::write(fx.root.join("AGENTS.md"), "# rules\n").unwrap();
    symlink("AGENTS.md", fx.root.join("CLAUDE.md")).unwrap();
    let r = skim_env(&fx.root, &["install", "--target", "claude-code"], &env);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.stdout.matches("  update ").count(), 1, "{}", r.stdout);
    assert!(fx.root.join("CLAUDE.md").is_symlink());
    let text = std::fs::read_to_string(fx.root.join("AGENTS.md")).unwrap();
    assert_eq!(text.matches("<!-- skim -->").count(), 1);

    // a dotfile manager's link in the home directory
    let kept = fx.root.join("dotfiles/claude.json");
    std::fs::create_dir(fx.root.join("dotfiles")).unwrap();
    std::fs::write(&kept, "{\n  \"theme\": \"dark\"\n}\n").unwrap();
    let link = fx.root.join(".claude.json");
    symlink("dotfiles/claude.json", &link).unwrap();
    let global = ["install", "--global", "--target", "claude-code"];
    assert_eq!(skim_env(&fx.root, &global, &env).code, 0);
    assert!(link.is_symlink());
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&kept).unwrap()).unwrap();
    assert_eq!(v["theme"], "dark");
    assert_eq!(v["mcpServers"]["skim"]["args"][0], "mcp");
}

#[test]
fn check_on_a_partial_clone_says_that_an_owner_is_unknown_until_the_objects_are_fetched() {
    let fx = Fixture::new("app");
    fx.git(&["init", "-q", "source"]);
    fx.git(&["-C", "source", "config", "uploadpack.allowFilter", "true"]);
    let one = "export const a = 1;\n";
    support::write_file(&fx.root, "source/package.json", "{\"name\":\"p\"}\n");
    for text in [one.to_string(), format!("{one}export const b = 2;\n")] {
        support::write_file(&fx.root, "source/a.ts", &text);
        fx.git(&["-C", "source", "add", "-A"]);
        fx.git(&["-C", "source", "commit", "-qm", "chore: text"]);
    }
    let url = format!("file://{}/source", fx.path());
    fx.git(&["clone", "-q", "--filter=blob:none", &url, "clone"]);
    let clone = fx.root.join("clone");
    support::write_file(&clone, "new.ts", one);

    let r = skim(&clone, &["check"]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    let line = |file: &str, text: &str| {
        let section = text
            .split("\n## ")
            .find(|s| s.contains(&format!(" {file}:")));
        let section = section.unwrap_or_else(|| panic!("no finding in {file}: {text}"));
        let at = section.find("owner: ").unwrap();
        section[at..].lines().next().unwrap().to_string()
    };
    let unknown = "owner: unknown (git blame could not read its history: ";
    assert!(line("a.ts", &r.stdout).starts_with(unknown), "{}", r.stdout);
    assert_eq!(line("new.ts", &r.stdout), "owner: none", "untracked");
    assert_eq!(r.stdout.matches("git fetch --refetch").count(), 1);

    let json: Value = serde_json::from_str(&skim(&clone, &["check", "--json"]).stdout).unwrap();
    let text = json.to_string();
    assert!(text.contains("\"source\":\"unknown\""), "{text}");
    assert_eq!(text.matches("git fetch --refetch").count(), 1, "{text}");
    let sarif = skim(&clone, &["check", "--format", "sarif"]).stdout;
    assert!(sarif.contains("\"ownerUnknown\""), "{sarif}");
    let mine = skim(&clone, &["check", "--owner", "t"]).stdout;
    assert!(
        mine.contains("the owner of 1 finding(s) is unknown") && mine.contains("leaves them out"),
        "{mine}"
    );
    assert_eq!(skim(&clone, &["report"]).code, 0);
    let page = std::fs::read_to_string(clone.join(".skim/report.html")).unwrap();
    assert!(page.contains("unknown (git blame could not read it)"));

    fx.git(&["-C", "clone", "fetch", "-q", "--refetch", "--no-filter"]);
    let r = skim(&clone, &["check"]);
    assert_eq!(
        line("a.ts", &r.stdout),
        "owner: t (git blame, 2 of 2 committed lines)"
    );
    assert!(!r.stdout.contains("unknown"), "{}", r.stdout);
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
    assert!(wait_for("watching").contains("reconciling every 100 ms"));
    wait_for("reindexed");
    support::wait_for_event_watcher(child.id());
    std::fs::write(fx.root.join("src/extra.ts"), "export const extra = 1;\n").unwrap();
    assert!(wait_for("re-extracted").contains("1 re-extracted (src/extra.ts)"));
    drop(child.stdin.take());
    assert!(wait_for("stopped").contains("stopped"));
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

/// A watcher and CLI reads on one index: a read never waits for the watcher and never answers from facts older than
/// the tree, with or without the watcher having seen the edit; a read while another connection holds the index's
/// write lock answers from the snapshot when it is current; and the watcher stops on SIGTERM.
#[test]
fn reads_beside_a_watcher_answer_from_the_tree_on_disk_even_when_it_has_not_seen_an_edit() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let fx = Fixture::new("app");
    fx.commit_all();
    // a long interval: the watcher sees an edit only through its events
    let mut child = Command::new(support::BIN)
        .args(["watch", "--interval", "600000", "--root", fx.path()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, lines) = std::sync::mpsc::channel();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let wait_for = |needle: &str| loop {
        let line = lines
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("watch logged no {needle:?}"));
        if line.contains(needle) {
            return line;
        }
    };
    wait_for("reindexed");
    let found = |name: &str| skim(&fx.root, &["discover", name, "--json"]);
    for round in 0..4 {
        let name = format!("watchProbe{round}");
        std::fs::write(
            fx.root.join(format!("src/probe{round}.ts")),
            format!("export function {name}() {{ return {round}; }}\n"),
        )
        .unwrap();
        // at once, before the watcher's refresh (due QUIET_MS after the event), and overlapping it; whichever writes the
        // edit first, the others find the index clean
        let reads: Vec<_> = (0..3)
            .map(|_| {
                let root = fx.root.clone();
                let name = name.clone();
                std::thread::spawn(move || skim(&root, &["discover", &name]))
            })
            .collect();
        for r in reads {
            let r = r.join().unwrap();
            assert_eq!(r.code, 0, "{round}: {}", r.stderr);
            assert!(
                r.stdout.contains(&format!("src/probe{round}.ts:{name}")),
                "{round}: {}",
                r.stdout
            );
        }
    }
    // once the edits are out of the racy window (a file read within 2 s of its mtime is read again and its stat
    // rewritten) and recorded, the index is clean: with another connection holding the write lock, a read answers
    // from its snapshot without waiting
    std::thread::sleep(std::time::Duration::from_millis(2_100));
    assert_eq!(found("watchProbe3").code, 0);
    let held = rusqlite::Connection::open(fx.root.join(".skim/skim.db")).unwrap();
    held.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    let r = found("watchProbe3");
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
    held.execute_batch("ROLLBACK").unwrap();
    // a change no event reports (git's exclude file): reads see it at once, without the watcher
    std::fs::write(fx.root.join(".git/info/exclude"), "src/probe0.ts\n").unwrap();
    assert_eq!(found("watchProbe0").code, 1, "excluded: no longer found");
    // SAFETY: kill sends a signal to the child this test spawned.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    wait_for("stopped");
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

/// An output that cannot be replaced fails the command and leaves the destination and its directory as they were; one
/// that can is replaced whole, with no temporary file left beside it.
#[test]
fn outputs_are_replaced_whole_and_a_failed_one_leaves_no_trace() {
    let fx = Fixture::new("app");
    for (args, out) in [
        (vec!["export", "--format", "scip"], "index.scip"),
        (vec!["report"], "report.html"),
    ] {
        let mut with_out = args.clone();
        with_out.extend(["--out", out]);
        // the destination is a non-empty directory: the replacement cannot succeed
        std::fs::create_dir_all(fx.root.join(out)).unwrap();
        std::fs::write(fx.root.join(out).join("keep"), "old").unwrap();
        let r = skim(&fx.root, &with_out);
        assert_ne!(r.code, 0, "{out}: {}", r.stdout);
        assert!(r.stderr.contains(out), "{out}: {}", r.stderr);
        assert_eq!(
            std::fs::read_to_string(fx.root.join(out).join("keep")).unwrap(),
            "old"
        );
        let stray: Vec<_> = std::fs::read_dir(&fx.root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(stray.is_empty(), "{out}: {stray:?}");
        std::fs::remove_dir_all(fx.root.join(out)).unwrap();

        std::fs::write(fx.root.join(out), "stale").unwrap();
        assert_eq!(skim(&fx.root, &with_out).code, 0);
        assert_ne!(std::fs::read(fx.root.join(out)).unwrap(), b"stale");
    }
}

/// A member declared without a body (an interface, trait or protocol method, an abstract method, a field, an enum member) is
/// shown with its callers.
#[test]
fn interface_members_are_shown_with_their_callers() {
    let root = skim::tmpdir::TmpDir::canonical("cli-interface-members");
    std::fs::create_dir_all(&*root).unwrap();
    let go = "package p\n\ntype C interface {\n\tRate() int\n}\n\nfunc Use(c C) int { return c.Rate() }\n";
    for (file, text) in [
        ("go.mod", "module example.com/c\n\ngo 1.22\n"),
        ("a.go", go),
        (
            "s.scala",
            "trait J {\n  def rate(): Int\n}\nabstract class K {\n  def r(a: Int): Int\n}\nobject O {\n  def use(j: J, k: K): Int = j.rate() + k.r(1)\n}\n",
        ),
        (
            "s.swift",
            "protocol J {\n  func rate() -> Int\n}\nfunc use(j: J) -> Int {\n  return j.rate()\n}\n",
        ),
        (
            "t.ts",
            "export interface Hook {\n  read(path: string): string;\n  size: number;\n}\nexport abstract class Base {\n  abstract run(x: string): string;\n  label?: string;\n}\nexport enum Color {\n  Red,\n}\nexport let later: string;\nexport function use(h: Hook, b: Base) {\n  return h.read(\"p\") + b.run(\"x\");\n}\n",
        ),
    ] {
        std::fs::write(root.join(file), text).unwrap();
    }
    assert_eq!(skim(&root, &["index"]).code, 0);
    for (target, declared, caller) in [
        ("a.go:C.Rate", "Rate() int", "a.go:Use"),
        ("s.scala:J.rate", "def rate(): Int", "s.scala:O.use"),
        ("s.scala:K.r", "def r(a: Int): Int", "s.scala:O.use"),
        ("s.swift:J.rate", "func rate() -> Int", "s.swift:use"),
        ("t.ts:Hook.read", "read(path: string): string;", "t.ts:use"),
        (
            "t.ts:Base.run",
            "abstract run(x: string): string;",
            "t.ts:use",
        ),
        ("t.ts:Hook.size", "size: number;", ""),
        ("t.ts:Base.label", "label?: string;", ""),
        ("t.ts:Color.Red", "Red,", ""),
        ("t.ts:later", "export let later: string;", ""),
    ] {
        for args in [
            vec!["context", target],
            vec!["context", target, "--brief"],
            vec!["explore", target],
        ] {
            let r = skim(&root, &args);
            assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
            assert!(
                r.stdout.contains(declared) && r.stdout.contains(caller),
                "{args:?}: {}",
                r.stdout
            );
        }
    }
}

/// A Rust function declared without a body (extern, trait signature) and called from project code: check
/// run to the end, the call passes its argument's taint through as an external call does (no safety claimed), and
/// navigation keeps the declaration and its caller.
#[test]
fn rust_bodiless_declarations_called_from_project_code_keep_check_and_navigation_working() {
    let root = skim::tmpdir::TmpDir::canonical("cli-rust-bodiless");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        r#"unsafe extern "C" {
    fn transform(p: &str) -> &str;
}

pub trait Port {
    fn send(&self, m: &str) -> i32;
}

pub fn handler(req: HttpRequest, port: &dyn Port) {
    let q = req.query_string();
    let t = unsafe { transform(q) };
    port.send(t);
    std::process::Command::new(t).spawn();
}
"#,
    )
    .unwrap();
    assert_eq!(skim(&root, &["index"]).code, 0);
    let r = skim(&root, &["check", "--json"]);
    assert_eq!(r.code, 1, "{}", r.stderr);
    let findings: Value = serde_json::from_str(&r.stdout).unwrap();
    assert!(
        findings.to_string().contains("taint:command-injection"),
        "the input still reaches the command through the extern: {}",
        r.stdout
    );
    for (args, has) in [
        (
            vec!["context", "src/lib.rs:transform"],
            "fn transform(p: &str) -> &str;",
        ),
        (
            vec!["context", "src/lib.rs:Port.send"],
            "fn send(&self, m: &str) -> i32;",
        ),
        (
            vec!["context", "src/lib.rs:handler"],
            "src/lib.rs:transform",
        ),
        (vec!["slice", "src/lib.rs:11", "--intra"], "transform(q)"),
        (
            vec!["slice", "src/lib.rs:handler", "--forward", "--effects"],
            "handler",
        ),
        (
            vec!["slice", "src/lib.rs:transform", "--backward"],
            "src/lib.rs:handler",
        ),
    ] {
        let r = skim(&root, &args);
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
        assert!(r.stdout.contains(has), "{args:?}: {}", r.stdout);
    }
}

#[test]
fn an_index_of_another_build_is_rebuilt_by_the_first_command() {
    let fx = Fixture::new("app");
    let entries = |out: &str| -> String {
        let at = out.find("## Entry points").unwrap();
        out[at..].split("\n\n").next().unwrap().to_string()
    };
    for args in [
        &["overview"][..],
        &["index"],
        &["surface"],
        &["check"],
        &["review"],
    ] {
        let _ = std::fs::remove_dir_all(fx.root.join(".skim"));
        let fresh = skim(&fx.root, args);
        let overview = entries(&skim(&fx.root, &["overview"]).stdout);
        assert!(!overview.contains("(0)"), "{overview}");
        std::fs::write(fx.root.join(".skim/kept.txt"), "kept").unwrap();
        age_index(&fx.root);
        let r = skim(&fx.root, args);
        assert_eq!(
            (r.code, &r.stdout),
            (fresh.code, &fresh.stdout),
            "{args:?}: {}",
            r.stderr
        );
        assert_eq!(
            r.stderr.matches("made by another skim build").count(),
            1,
            "{}",
            r.stderr
        );
        let again = skim(&fx.root, &["overview"]);
        assert_eq!(entries(&again.stdout), overview);
        assert!(
            !again.stderr.contains("another skim build"),
            "{}",
            again.stderr
        );
        assert_eq!(
            std::fs::read_to_string(fx.root.join(".skim/kept.txt")).unwrap(),
            "kept"
        );
    }
}

/// The taint findings an index of .skim holds.
fn taint_in(fx: &Fixture, name: &str) -> usize {
    let dir = fx.root.join(".skim");
    let db = names(&dir)
        .into_iter()
        .find(|n| n.starts_with(name))
        .unwrap();
    let store = skim::store::open_readonly(dir.join(db).to_str().unwrap())
        .unwrap()
        .unwrap();
    let all = store.list_findings().unwrap();
    all.iter()
        .filter(|f| f.rule_id.starts_with("taint:"))
        .count()
}

/// Makes the cached taint results of an index say that no file has a finding.
fn say_clean(fx: &Fixture, name: &str) {
    let dir = fx.root.join(".skim");
    let db = names(&dir)
        .into_iter()
        .find(|n| n.starts_with(name))
        .unwrap();
    let store = skim::store::open_database(dir.join(db).to_str().unwrap()).unwrap();
    for mut row in store.list_check_cache("taint").unwrap() {
        let header: Vec<&str> = row.results.splitn(3, '\n').take(2).collect();
        row.results = format!("{}\n[]", header.join("\n"));
        store.upsert_check_cache("taint", &row).unwrap();
    }
}

#[test]
fn a_review_analyzes_a_file_once_for_both_revisions() {
    let fx = Fixture::new("app");
    write_file(
        &fx.root,
        "py/app.py",
        "from flask import request\n\ndef view(cursor):\n    cursor.execute('SELECT ' + request.args.get('n'))\n",
    );
    write_file(&fx.root, "py/other.py", "def other(x):\n    return x\n");
    fx.commit_all();
    // what an index knows is told apart from a new analysis by making it wrong
    skim(&fx.root, &["check"]);
    assert_eq!(taint_in(&fx, "skim.db"), 1);
    say_clean(&fx, "skim.db");
    skim(&fx.root, &["review"]);
    assert_eq!(
        taint_in(&fx, "base-"),
        0,
        "the base takes over the live index"
    );

    std::fs::remove_dir_all(fx.root.join(".skim")).unwrap();
    skim(&fx.root, &["review"]);
    assert_eq!((taint_in(&fx, "skim.db"), taint_in(&fx, "base-")), (1, 1));
    say_clean(&fx, "base-");
    std::fs::remove_file(fx.root.join(".skim/skim.db")).unwrap();
    skim(&fx.root, &["review"]);
    assert_eq!(
        taint_in(&fx, "skim.db"),
        0,
        "the live index takes over the base"
    );
    write_file(&fx.root, "py/other.py", "def other(x):\n    return x + 1\n");
    fx.git(&["add", "-A"]);
    skim(&fx.root, &["review", "--staged"]);
    assert_eq!(
        taint_in(&fx, "head-"),
        0,
        "the staged index takes over the base"
    );
}

/// A commit made while git blame runs is in its answer and not in what was read before: the answer is shown, not kept.
#[test]
fn an_owner_found_while_its_inputs_move_is_not_kept() {
    use std::os::unix::fs::PermissionsExt;
    // while git runs the command, and what takes it back afterwards
    let cases = [
        (
            "a commit",
            "blame",
            "git -c user.name=Bob -c user.email=b@t commit -qam 'chore: more'",
            "git reset -q --soft HEAD^",
        ),
        (
            "a commit of the same text",
            "blame",
            "git -c user.name=x -c user.email=x@t commit -q --amend --no-edit --author 'Cid <c@t>'",
            "git reset -q --soft HEAD@{1}",
        ),
        (
            "an edit",
            "blame",
            "cp src/ui/view.ts .skim/whole; head -n 520 .skim/whole > src/ui/view.ts",
            "cp .skim/whole src/ui/view.ts",
        ),
        (
            "other parents",
            "log",
            "mkdir -p .git/info; git rev-parse HEAD HEAD@{1} | xargs > .git/info/grafts",
            "rm .git/info/grafts",
        ),
    ];
    for (what, command, act, back) in cases {
        let fx = Fixture::new("app");
        let file = fx.root.join("src/ui/view.ts");
        let text = std::fs::read_to_string(&file).unwrap();
        let more = "// more\n".repeat(600);
        if what == "an edit" {
            std::fs::write(&file, text.clone() + &more).unwrap();
        }
        fx.commit_all();
        if what == "a commit" {
            std::fs::write(&file, text + &more).unwrap();
        }
        let bin = fx.root.join(".skim/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let git = bin.join("git");
        std::fs::write(
            &git,
            format!(
                "#!/bin/sh\nPATH=\"$REAL_PATH\"\ncase \" $* \" in *\" {command} \"*)\n\
                 if mkdir \"$ONCE\" 2>/dev/null; then\n(cd \"$ROOT\"; {act}); : > \"$ONCE/done\"\nfi\n\
                 while [ ! -e \"$ONCE/done\" ]; do sleep 0.1; done;;\nesac\nexec git \"$@\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        let real = std::env::var("PATH").unwrap();
        let path = format!("{}:{real}", bin.display());
        let once = fx.root.join(".skim/once");
        let plain = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ];
        let check = |env: &[(&str, &str)]| {
            skim_env(
                &fx.root,
                &["check", "--all", "--json"],
                &[&plain[..], env].concat(),
            )
            .stdout
        };
        if what == "other parents" {
            check(&[]);
            fx.git(&[
                "commit",
                "-q",
                "--amend",
                "--no-edit",
                "--author",
                "Cid <c@t>",
            ]);
        }
        let during = check(&[
            ("PATH", &path),
            ("REAL_PATH", &real),
            ("ROOT", fx.root.to_str().unwrap()),
            ("ONCE", once.to_str().unwrap()),
        ]);
        assert!(once.join("done").exists(), "{what}");
        assert!(what != "a commit" || during.contains("Bob"), "{during}");
        assert!(
            what != "a commit of the same text" || during.contains("Cid"),
            "{during}"
        );
        let undone = std::process::Command::new("sh")
            .args(["-c", back])
            .current_dir(&fx.root)
            .status()
            .unwrap();
        assert!(undone.success(), "{what}");
        let warm = check(&[]);
        let _ = std::fs::remove_dir_all(fx.root.join(".skim/owners"));
        assert_eq!(warm, check(&[]), "{what}");
        assert!(!warm.contains("Bob"), "{what}");
    }
}
