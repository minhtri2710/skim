//! The stdio MCP server through the binary: lifecycle, the ten tools, schemas, session isolation and failure kinds
//! (test/mcp.test.ts).

mod support;

use serde_json::json;
use support::{Fixture, Mcp};

const TOOLS: [&str; 10] = [
    "skim_explore",
    "skim_discover",
    "skim_context",
    "skim_show",
    "skim_refs",
    "skim_trace",
    "skim_slice",
    "skim_review",
    "skim_check",
    "skim_audit",
];

#[test]
fn initialize_reports_the_server_and_tools_list_has_exactly_the_ten_tools() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    let init = mcp.initialize();
    assert_eq!(init["result"]["serverInfo"]["name"], "skim");
    assert_eq!(
        init["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .starts_with("skim answers code questions from a local fact graph")
    );
    let list = mcp.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        TOOLS
    );
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
        assert!(t["description"].as_str().unwrap().len() > 40);
    }
    let by = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap();
    assert_eq!(
        by("skim_audit")["annotations"],
        json!({"readOnlyHint": false, "idempotentHint": true, "openWorldHint": true})
    );
    assert_eq!(
        by("skim_check")["annotations"],
        json!({"readOnlyHint": true, "openWorldHint": true})
    );
    assert_eq!(
        by("skim_explore")["annotations"],
        json!({"readOnlyHint": true, "openWorldHint": false})
    );
    assert_eq!(
        by("skim_explore")["inputSchema"]["properties"]["budget"]["minimum"],
        50
    );
    assert_eq!(mcp.finish(), 0);
}

#[test]
fn every_tool_answers_with_text_and_a_structured_envelope() {
    let fx = Fixture::new("app");
    fx.commit_all();
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let calls = [
        ("skim_explore", json!({})),
        ("skim_discover", json!({"query": "saveOrder"})),
        ("skim_context", json!({"target": "src/db.ts:saveOrder"})),
        ("skim_show", json!({"targets": "src/db.ts:1-3"})),
        ("skim_refs", json!({"target": "src/db.ts:saveOrder"})),
        (
            "skim_trace",
            json!({"mode": "callers", "target": "src/db.ts:saveOrder"}),
        ),
        ("skim_slice", json!({"target": "src/db.ts:saveOrder"})),
        ("skim_review", json!({})),
        ("skim_check", json!({})),
    ];
    for (name, args) in calls {
        let a = mcp.call(name, args);
        assert!(!Mcp::is_error(&a), "{name}: {a}");
        assert!(Mcp::text(&a).starts_with("# "), "{name}");
        let env = &a["result"]["structuredContent"];
        for key in ["title", "confidence", "caveats", "next", "data"] {
            assert!(env.get(key).is_some(), "{name} envelope has {key}");
        }
    }
    mcp.finish();
}

#[test]
fn trace_modes_and_blast_through_review() {
    let fx = Fixture::new("app");
    fx.commit_all();
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    for (args, title) in [
        (
            json!({"mode": "callees", "target": "src/db.ts:saveOrder", "depth": 2}),
            "# callees of src/db.ts:saveOrder (depth 2)",
        ),
        (
            json!({"mode": "deps", "target": "src/db.ts"}),
            "# deps of src/db.ts",
        ),
        (json!({"mode": "graph"}), "# module graph"),
        (json!({"mode": "graph", "format": "json"}), "# module graph"),
    ] {
        assert!(
            Mcp::text(&mcp.call("skim_trace", args)).starts_with(title),
            "{title}"
        );
    }
    let range = mcp.call("skim_review", json!({"base": "HEAD"}));
    assert!(
        Mcp::text(&range).starts_with("# blast radius"),
        "{}",
        Mcp::text(&range)
    );
    mcp.finish();
}

#[test]
fn failures_are_told_apart_validation_target_missing_argument_and_unknown_tool() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let cases = [
        (
            "skim_context",
            json!({"target": "a"}),
            "MCP error -32602: Input validation error: Invalid arguments for tool skim_context: Too small: expected string to have >=3 characters at target",
        ),
        (
            "skim_context",
            json!({}),
            "MCP error -32602: Input validation error: Invalid arguments for tool skim_context: Invalid input: expected string, received undefined at target",
        ),
        (
            "skim_context",
            json!({"target": "src/nope.ts:x"}),
            "error: \"src/nope.ts\" is not an indexed source file",
        ),
        (
            "skim_trace",
            json!({"mode": "callers"}),
            "error: mode=callers needs a target",
        ),
        (
            "skim_trace",
            json!({"mode": "path", "target": "src/db.ts:saveOrder"}),
            "error: mode=path needs to (the target to reach)",
        ),
        (
            "skim_slice",
            json!({"target": "src/db.ts:saveOrder", "depth": 60}),
            "MCP error -32602: Input validation error: Invalid arguments for tool skim_slice: Too big: expected number to be <=50 at depth",
        ),
        (
            "skim_explore",
            json!({"budget": 10}),
            "MCP error -32602: Input validation error: Invalid arguments for tool skim_explore: Too small: expected number to be >=50 at budget",
        ),
        (
            "skim_review",
            json!({"mode": "staged", "base": "HEAD"}),
            "error: give mode, or base/head for a blast radius, not both",
        ),
        (
            "nope_tool",
            json!({}),
            "MCP error -32602: Tool nope_tool not found",
        ),
    ];
    for (name, args, text) in cases {
        let a = mcp.call(name, args.clone());
        assert!(Mcp::is_error(&a), "{name} {args}");
        assert_eq!(Mcp::text(&a), text, "{name} {args}");
    }
    // a failed call leaves the server usable
    assert!(!Mcp::is_error(&mcp.call("skim_explore", json!({}))));
    mcp.finish();
}

#[test]
fn non_ascii_scopes_and_targets_round_trip() {
    let fx = Fixture::new("app");
    std::fs::create_dir_all(fx.root.join("src/ünï")).unwrap();
    std::fs::write(
        fx.root.join("src/ünï/ç.ts"),
        "export function grüße(): string {\n  return \"héllo 😀\";\n}\n",
    )
    .unwrap();
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let scoped = mcp.call("skim_explore", json!({"scope": "src/ünï/ç.ts"}));
    assert!(
        Mcp::text(&scoped).starts_with("# explore src/ünï/ç.ts")
            && Mcp::text(&scoped).contains("src/ünï/ç.ts:grüße")
    );
    let ctx = mcp.call("skim_context", json!({"target": "src/ünï/ç.ts:grüße"}));
    assert!(Mcp::text(&ctx).contains("héllo 😀"));
    let found = mcp.call(
        "skim_discover",
        json!({"query": "héllo", "scope": "src/ünï"}),
    );
    assert!(Mcp::text(&found).contains("src/ünï/ç.ts:2"));
    let none = mcp.call("skim_explore", json!({"scope": "src/ünï/zzz.ts"}));
    assert!(Mcp::text(&none).contains("no files under src/ünï/zzz.ts"));
    mcp.finish();
}

#[test]
fn every_call_refreshes_the_index_so_an_edit_between_calls_is_seen() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    assert!(
        Mcp::text(&mcp.call(
            "skim_discover",
            json!({"query": "freshlyAdded", "in": "code"})
        ))
        .contains("Symbols (0)")
            || !Mcp::text(&mcp.call("skim_discover", json!({"query": "freshlyAdded"})))
                .contains("src/fresh.ts:freshlyAdded")
    );
    std::fs::write(
        fx.root.join("src/fresh.ts"),
        "export function freshlyAdded() { return 1; }\n",
    )
    .unwrap();
    assert!(
        Mcp::text(&mcp.call("skim_discover", json!({"query": "freshlyAdded"})))
            .contains("src/fresh.ts:freshlyAdded")
    );
    std::fs::remove_file(fx.root.join("src/fresh.ts")).unwrap();
    assert!(
        !Mcp::text(&mcp.call("skim_discover", json!({"query": "freshlyAdded"})))
            .contains("src/fresh.ts:freshlyAdded")
    );
    mcp.finish();
}

#[test]
fn requests_sent_back_to_back_are_all_answered_even_while_files_change() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let n = 12;
    for i in 0..n {
        if i % 3 == 0 {
            std::fs::write(
                fx.root.join(format!("src/burst{i}.ts")),
                format!("export const burst{i} = {i};\n"),
            )
            .unwrap();
        }
        mcp.send(&json!({"jsonrpc": "2.0", "id": 100 + i, "method": "tools/call", "params": {"name": "skim_explore", "arguments": {"query": format!("burst{}", i - i % 3)}}}));
    }
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..n {
        let a = mcp.recv();
        assert!(!Mcp::is_error(&a), "{a}");
        seen.insert(a["id"].as_u64().unwrap());
    }
    assert_eq!(seen.len(), n as usize);
    mcp.finish();
}

#[test]
fn reuse_replaces_a_section_sent_unchanged_and_off_by_default_every_answer_stands_alone() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let args = json!({"target": "src/db.ts:saveOrder"});
    let first = Mcp::text(&mcp.call("skim_context", args.clone()));
    assert_eq!(Mcp::text(&mcp.call("skim_context", args.clone())), first);
    let reused = Mcp::text(&mcp.call(
        "skim_context",
        json!({"target": "src/db.ts:saveOrder", "reuse": true}),
    ));
    assert!(
        reused.contains("unchanged since \"context of src/db.ts:saveOrder\"")
            && reused.contains("reuse: "),
        "{reused}"
    );
    // an edit changes the index generation, so everything is sent in full again
    std::fs::write(fx.root.join("src/touch.ts"), "export const t = 1;\n").unwrap();
    let after = Mcp::text(&mcp.call(
        "skim_context",
        json!({"target": "src/db.ts:saveOrder", "reuse": true}),
    ));
    assert!(!after.contains("unchanged since"), "{after}");
    mcp.finish();
}

#[test]
fn separate_servers_do_not_share_memory_of_sent_sections() {
    let fx = Fixture::new("app");
    let args = json!({"target": "src/db.ts:saveOrder", "reuse": true});
    let mut a = Mcp::start(&fx.root);
    a.initialize();
    a.call("skim_context", args.clone());
    let mut b = Mcp::start(&fx.root);
    b.initialize();
    assert!(!Mcp::text(&b.call("skim_context", args)).contains("unchanged since"));
    a.finish();
    b.finish();
}

#[test]
fn budgets_bound_text_and_structured_content_together() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let full = mcp.call("skim_check", json!({}));
    let small = mcp.call("skim_check", json!({"budget": 60}));
    assert!(Mcp::text(&small).len() < Mcp::text(&full).len());
    assert!(
        small["result"]["structuredContent"].to_string().len()
            < full["result"]["structuredContent"].to_string().len()
    );
    mcp.finish();
}

#[test]
fn the_server_exits_cleanly_when_the_client_disconnects_and_keeps_stdout_for_protocol_only() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    // recv panics on any non-JSON line, so reading several answers proves stdout is protocol-only
    for _ in 0..3 {
        mcp.call("skim_explore", json!({}));
    }
    assert_eq!(mcp.finish(), 0);
}

#[test]
fn watch_mode_keeps_the_index_current_between_calls() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start_with(&fx.root, &["--watch", "--interval", "100"]);
    mcp.initialize();
    mcp.call("skim_explore", json!({}));
    std::fs::write(
        fx.root.join("src/watched.ts"),
        "export function watchedFn() {}\n",
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1200));
    assert!(
        Mcp::text(&mcp.call("skim_discover", json!({"query": "watchedFn"})))
            .contains("src/watched.ts:watchedFn")
    );
    assert_eq!(mcp.finish(), 0);
}

#[test]
fn the_binary_needs_no_network_and_no_runtime_files_beside_it() {
    let fx = Fixture::new("app");
    let exe = std::env::temp_dir().join(format!("skim-lone-{}", std::process::id()));
    std::fs::copy(support::BIN, &exe).unwrap();
    let out = std::process::Command::new(&exe)
        .args(["explore", "--root", fx.path()])
        .env_clear()
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .current_dir(&fx.root)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&exe);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("# explore the repository"));
}
