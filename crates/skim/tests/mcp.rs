//! The stdio MCP server through the binary: lifecycle, the ten tools, schemas, session isolation and failure kinds
//! (test/mcp.test.ts).

mod support;

use serde_json::json;
use skim::tmpdir::TmpDir;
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
        json!({"readOnlyHint": false, "openWorldHint": false})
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
            json!({"target": ""}),
            "MCP error -32602: Input validation error: Invalid arguments for tool skim_context: Too small: expected string to have >=1 characters at target",
        ),
        (
            "skim_context",
            json!({"target": "zzqq"}),
            "error: invalid target \"zzqq\": expected <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>",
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
    // an unrelated edit changes the index generation: the same request is a delta in which nothing it cited changed
    std::fs::write(fx.root.join("src/touch.ts"), "export const t = 1;\n").unwrap();
    let after = mcp.call(
        "skim_context",
        json!({"target": "src/db.ts:saveOrder", "reuse": true}),
    );
    let delta = &after["result"]["structuredContent"]["data"]["delta"];
    assert_eq!(delta["invalidated"], json!([]), "{delta}");
    assert_eq!(delta["changed"], json!([]), "{delta}");
    assert!(Mcp::text(&after).contains("unchanged since"));
    // another target was never sent whole in this session: it stands alone
    let other = Mcp::text(&mcp.call(
        "skim_context",
        json!({"target": "src/db.ts:findOrder", "reuse": true}),
    ));
    assert!(
        !other.contains("unchanged since") && !other.contains("Delta since"),
        "{other}"
    );
    mcp.finish();
}

/// A payment module with a guarded charge, a fee and a log it calls, and two callers in their own files.
fn delta_project(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    let w = |p: &str, t: &str| support::write_file(&root, p, t);
    w("package.json", "{}\n");
    w(
        "src/pay.ts",
        "import { fee } from \"./fee\";\nimport { log } from \"./log\";\nexport function charge(amount: number): number {\n  if (amount <= 0) {\n    throw new Error(\"bad amount\");\n  }\n  log(amount);\n  return amount + fee(amount);\n}\n",
    );
    w(
        "src/fee.ts",
        "export function fee(a: number): number {\n  return a / 10;\n}\n",
    );
    w(
        "src/log.ts",
        "export function log(x: number): void {\n  console.log(x);\n}\n",
    );
    w(
        "src/api.ts",
        "import { charge } from \"./pay\";\nexport function checkout(): number {\n  return charge(5);\n}\n",
    );
    w(
        "src/batch.ts",
        "import { charge } from \"./pay\";\nexport function nightly(): number {\n  return charge(1);\n}\n",
    );
    root
}

/// Every citation of an answer (structured) and every numbered line of its text hold the file's lines now.
fn assert_current(root: &std::path::Path, answer: &serde_json::Value) {
    let lines_of = |f: &str| -> Vec<String> {
        std::fs::read_to_string(root.join(f))
            .unwrap_or_default()
            .split('\n')
            .map(String::from)
            .collect()
    };
    let structured = &answer["result"]["structuredContent"];
    for c in structured["citations"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let file = lines_of(c["file"].as_str().unwrap());
        let start = c["start"].as_u64().unwrap() as usize;
        for (i, l) in c["lines"].as_array().unwrap().iter().enumerate() {
            assert_eq!(
                file.get(start + i - 1).map(String::as_str),
                l.as_str(),
                "stale citation {c}"
            );
        }
    }
    let text = Mcp::text(answer);
    let mut file: Option<String> = None;
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("## Source ") {
            file = h.split(':').next().map(String::from);
        } else if l.starts_with("## ") {
            file = None;
        } else if let (Some(f), Some((n, rest))) = (&file, l.trim_start().split_once("| "))
            && let Ok(n) = n.parse::<usize>()
        {
            assert_eq!(
                lines_of(f).get(n - 1).map(String::as_str),
                Some(rest),
                "stale line {n} of {f}"
            );
        }
    }
}

fn delta_of(answer: &serde_json::Value) -> serde_json::Value {
    answer["result"]["structuredContent"]["data"]["delta"].clone()
}

fn titles(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn after_an_edit_a_reuse_is_a_delta_from_the_whole_answer_the_client_holds() {
    let root = delta_project("mcp-delta-edit");
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let ask = json!({"target": "src/pay.ts:charge", "reuse": true});
    let first = mcp.call("skim_context", ask.clone());
    assert!(delta_of(&first).is_null(), "no baseline yet: a full answer");
    assert!(!Mcp::text(&first).contains("Delta since"));
    // same generation: a reference, no delta
    let same = mcp.call("skim_context", ask.clone());
    assert!(delta_of(&same).is_null());
    assert!(Mcp::text(&same).contains("unchanged since \"context of src/pay.ts:charge\""));
    // the body changes: same lines, one call more
    support::write_file(
        &root,
        "src/pay.ts",
        "import { fee } from \"./fee\";\nimport { log } from \"./log\";\nexport function charge(amount: number): number {\n  if (amount <= 0) {\n    throw new Error(\"bad amount\");\n  }\n  log(amount + 1);\n  return amount + fee(amount) + fee(1);\n}\n",
    );
    let after = mcp.call("skim_context", ask.clone());
    let text = Mcp::text(&after);
    let d = delta_of(&after);
    assert!(text.contains("## Delta since generation "), "{text}");
    assert!(d["current"].as_f64() > d["base"].as_f64(), "{d}");
    assert_eq!(d["answer"], "context of src/pay.ts:charge");
    let changed = titles(&d["changed"]);
    assert!(
        changed.iter().any(|t| t.starts_with("Source src/pay.ts")),
        "{d}"
    );
    assert!(
        titles(&d["unchanged"])
            .iter()
            .any(|t| t.starts_with("Callers")),
        "{d}"
    );
    assert_eq!(
        d["invalidated"],
        json!([{"file": "src/pay.ts", "now": "changed"}])
    );
    assert!(
        text.contains("invalidated: src/pay.ts changed since generation"),
        "{text}"
    );
    // the changed source is sent in full from the new text, the callers only referenced
    assert!(
        text.contains("8|   return amount + fee(amount) + fee(1);"),
        "{text}"
    );
    assert!(!text.contains("log(amount);"), "{text}");
    assert_current(&root, &after);
    // the delta became the new baseline: unchanged now, so a plain reference again
    let again = mcp.call("skim_context", ask.clone());
    assert!(delta_of(&again).is_null());
    assert!(Mcp::text(&again).contains("unchanged since"));
    // without reuse, every answer stands alone
    let plain = mcp.call("skim_context", json!({"target": "src/pay.ts:charge"}));
    assert!(delta_of(&plain).is_null() && !Mcp::text(&plain).contains("unchanged since"));
    mcp.finish();
}

#[test]
fn a_deleted_caller_is_removed_and_a_renamed_target_invalidates_the_earlier_answer() {
    let root = delta_project("mcp-delta-rename");
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let ask = json!({"target": "src/pay.ts:charge", "reuse": true});
    mcp.call("skim_context", ask.clone());
    std::fs::remove_file(root.join("src/batch.ts")).unwrap();
    let after = mcp.call("skim_context", ask.clone());
    let d = delta_of(&after);
    let text = Mcp::text(&after);
    assert!(
        titles(&d["changed"])
            .iter()
            .any(|t| t.starts_with("Callers (1)")),
        "{d}"
    );
    assert!(
        titles(&d["unchanged"])
            .iter()
            .any(|t| t.starts_with("Source src/pay.ts")),
        "{d}"
    );
    assert_eq!(d["invalidated"], json!([]), "src/pay.ts did not change");
    assert!(!text.contains("nightly"), "{text}");
    assert_current(&root, &after);
    // the target's file is renamed: the request fails, and the answer the client held is invalidated
    std::fs::rename(root.join("src/pay.ts"), root.join("src/payment.ts")).unwrap();
    let api = std::fs::read_to_string(root.join("src/api.ts"))
        .unwrap()
        .replace("./pay\"", "./payment\"");
    support::write_file(&root, "src/api.ts", &api);
    let gone = mcp.call("skim_context", ask.clone());
    assert!(Mcp::is_error(&gone), "{gone}");
    assert!(
        Mcp::text(&gone)
            .contains("invalidated: the earlier answer \"context of src/pay.ts:charge\""),
        "{gone}"
    );
    // the new name has no baseline: a full answer, all from the current text
    let renamed = mcp.call(
        "skim_context",
        json!({"target": "src/payment.ts:charge", "reuse": true}),
    );
    assert!(delta_of(&renamed).is_null());
    assert!(!Mcp::text(&renamed).contains("unchanged since"));
    assert_current(&root, &renamed);
    // the file comes back: the old request has no baseline any more, so it is answered whole
    std::fs::rename(root.join("src/payment.ts"), root.join("src/pay.ts")).unwrap();
    let back = mcp.call("skim_context", ask);
    assert!(delta_of(&back).is_null() && !Mcp::text(&back).contains("unchanged since"));
    mcp.finish();
}

#[test]
fn an_edit_to_a_cited_file_of_explore_is_a_delta_and_a_budgeted_or_unknown_answer_is_no_baseline() {
    let root = delta_project("mcp-delta-explore");
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    // a compacted answer is no baseline: after an edit the reuse is answered whole
    let cut = mcp.call(
        "skim_context",
        json!({"target": "src/pay.ts:charge", "budget": 120}),
    );
    assert!(
        Mcp::text(&cut).contains("omitted") || Mcp::text(&cut).contains("insufficient"),
        "{}",
        Mcp::text(&cut)
    );
    let explore = json!({"query": "src/fee.ts:fee", "reuse": true});
    mcp.call("skim_explore", explore.clone());
    support::write_file(
        &root,
        "src/fee.ts",
        "export function fee(a: number): number {\n  return a / 20;\n}\n",
    );
    let whole = mcp.call(
        "skim_context",
        json!({"target": "src/pay.ts:charge", "reuse": true}),
    );
    assert!(
        delta_of(&whole).is_null(),
        "a compacted answer is no baseline"
    );
    assert!(
        !Mcp::text(&whole).contains("unchanged since"),
        "{}",
        Mcp::text(&whole)
    );
    let d = mcp.call("skim_explore", explore);
    let delta = delta_of(&d);
    assert_eq!(
        delta["invalidated"],
        json!([{"file": "src/fee.ts", "now": "changed"}]),
        "{delta}"
    );
    assert!(
        Mcp::text(&d).contains("2|   return a / 20;"),
        "{}",
        Mcp::text(&d)
    );
    assert_current(&root, &d);
    // another server knows nothing the client was sent: a full answer
    let mut other = Mcp::start(&root);
    other.initialize();
    let fresh = other.call(
        "skim_explore",
        json!({"query": "src/fee.ts:fee", "reuse": true}),
    );
    assert!(delta_of(&fresh).is_null() && !Mcp::text(&fresh).contains("unchanged since"));
    other.finish();
    mcp.finish();
}

#[test]
fn a_symbol_moved_to_another_file_flags_the_old_file_gone_and_cites_only_the_new_one() {
    let root = delta_project("mcp-delta-move");
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let ask = json!({"query": "fee", "reuse": true});
    let first = mcp.call("skim_explore", ask.clone());
    assert!(
        Mcp::text(&first).contains("src/fee.ts"),
        "{}",
        Mcp::text(&first)
    );
    std::fs::remove_file(root.join("src/fee.ts")).unwrap();
    support::write_file(
        &root,
        "src/rates.ts",
        "export function fee(a: number): number {\n  return a / 10;\n}\n",
    );
    let pay = std::fs::read_to_string(root.join("src/pay.ts"))
        .unwrap()
        .replace("./fee\"", "./rates\"");
    support::write_file(&root, "src/pay.ts", &pay);
    let moved = mcp.call("skim_explore", ask);
    let d = delta_of(&moved);
    assert_eq!(
        d["invalidated"],
        json!([{"file": "src/fee.ts", "now": "gone"}]),
        "{d}"
    );
    let text = Mcp::text(&moved);
    assert!(
        text.contains("invalidated: src/fee.ts is not in the index now"),
        "{text}"
    );
    assert!(text.contains("src/rates.ts"), "{text}");
    let structured = &moved["result"]["structuredContent"];
    assert!(
        structured["citations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["file"] == "src/rates.ts"),
        "{structured}"
    );
    assert_current(&root, &moved);
    mcp.finish();
}

#[test]
fn a_session_keeps_sixteen_baselines_and_answers_a_forgotten_one_whole() {
    let root = delta_project("mcp-delta-evict");
    for i in 0..16 {
        support::write_file(
            &root,
            &format!("src/n{i}.ts"),
            &format!("export function n{i}(): number {{\n  return {i};\n}}\n"),
        );
    }
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let ask = json!({"target": "src/pay.ts:charge", "reuse": true});
    mcp.call("skim_context", ask.clone());
    for i in 0..16 {
        mcp.call(
            "skim_context",
            json!({"target": format!("src/n{i}.ts:n{i}"), "reuse": true}),
        );
    }
    support::write_file(
        &root,
        "src/n0.ts",
        "export function n0(): number {\n  return 100;\n}\n",
    );
    let kept = mcp.call(
        "skim_context",
        json!({"target": "src/n0.ts:n0", "reuse": true}),
    );
    assert_eq!(
        delta_of(&kept)["invalidated"],
        json!([{"file": "src/n0.ts", "now": "changed"}])
    );
    assert_current(&root, &kept);
    let evicted = mcp.call("skim_context", ask);
    assert!(
        delta_of(&evicted).is_null(),
        "the oldest baseline was forgotten"
    );
    assert!(!Mcp::text(&evicted).contains("unchanged since"));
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

fn stored_generation(root: &std::path::Path) -> u64 {
    let db = rusqlite::Connection::open(root.join(".skim/skim.db")).unwrap();
    db.query_row("SELECT value FROM meta WHERE key = 'generation'", [], |r| {
        r.get::<_, String>(0)
    })
    .map_or(0, |g| g.parse().unwrap())
}

/// The server keeps the index current without a call: it listens for file system events and reconciles. The interval is
/// short because the system may deliver an event late or never; what an event wakes is tested in watch.rs.
#[test]
fn a_watching_server_listens_for_events_and_reindexes_without_a_call() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start_with(&fx.root, &["--watch", "--interval", "200"]);
    mcp.initialize();
    support::wait_for_event_watcher(mcp.pid());
    // waits for the file itself, not for a higher generation: a run that lists the files before the write and reads the
    // tsconfig's include after it extracts every file again and raises the generation without the new file; the next run
    // finds it
    let db = rusqlite::Connection::open(fx.root.join(".skim/skim.db")).unwrap();
    let wait_for_file = |path: &str| {
        let started = std::time::Instant::now();
        while !db
            .query_row("SELECT count(*) FROM files WHERE path = ?1", [path], |r| {
                r.get::<_, i64>(0)
            })
            .is_ok_and(|n| n == 1)
        {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(30),
                "the watcher did not index {path}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    wait_for_file("src/db.ts");
    std::fs::write(
        fx.root.join("src/watched.ts"),
        "export function watchedFn() {}\n",
    )
    .unwrap();
    wait_for_file("src/watched.ts");
    assert_eq!(mcp.finish(), 0);
}

/// With a reconciling interval longer than the test, reads stay correct whether or not the watcher has seen an edit,
/// beside a CLI process writing the same index, and after a change no event reports (git's exclude file).
#[test]
fn reads_of_a_watching_server_never_wait_for_the_watcher() {
    let fx = Fixture::new("app");
    fx.commit_all();
    let mut mcp = Mcp::start_with(&fx.root, &["--watch", "--interval", "600000"]);
    mcp.initialize();
    mcp.call("skim_explore", json!({}));
    std::fs::write(
        fx.root.join("src/watched.ts"),
        "export function watchedFn() {}\n",
    )
    .unwrap();
    assert!(
        Mcp::text(&mcp.call("skim_discover", json!({"query": "watchedFn"})))
            .contains("src/watched.ts:watchedFn")
    );
    // a CLI process edits and reads the same index while the server answers
    let root = fx.root.clone();
    let cli = std::thread::spawn(move || {
        for i in 0..3 {
            std::fs::write(
                root.join(format!("src/cli{i}.ts")),
                format!("export function cliFn{i}() {{}}\n"),
            )
            .unwrap();
            let r = support::skim(&root, &["discover", &format!("cliFn{i}")]);
            assert_eq!(r.code, 0, "{}", r.stderr);
        }
    });
    for _ in 0..6 {
        assert!(!Mcp::is_error(&mcp.call("skim_explore", json!({}))));
    }
    cli.join().unwrap();
    for i in 0..3 {
        assert!(
            Mcp::text(&mcp.call("skim_discover", json!({"query": format!("cliFn{i}")})))
                .contains(&format!("src/cli{i}.ts:cliFn{i}"))
        );
    }
    std::fs::write(fx.root.join(".git/info/exclude"), "src/watched.ts\n").unwrap();
    let text = Mcp::text(&mcp.call("skim_discover", json!({"query": "watchedFn"})));
    assert!(!text.contains("src/watched.ts:watchedFn"), "{text}");
    assert_eq!(mcp.finish(), 0);
}

#[test]
fn the_binary_needs_no_network_and_no_runtime_files_beside_it() {
    let fx = Fixture::new("app");
    let lone = TmpDir::new("lone");
    let exe = lone.join("skim");
    std::fs::copy(support::BIN, &exe).unwrap();
    let out = std::process::Command::new(&exe)
        .args(["explore", "--root", fx.path()])
        .env_clear()
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .current_dir(&fx.root)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("# explore the repository"));
}

fn call_message(id: u64, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
}

#[test]
fn a_read_is_answered_while_a_check_waits_on_a_held_index_writer() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    mcp.call("skim_explore", json!({}));
    // another connection holds the index's write lock: a check cannot store its findings until it lets go
    let db = fx.root.join(".skim/skim.db");
    let held = rusqlite::Connection::open(&db).unwrap();
    held.execute_batch("BEGIN IMMEDIATE").unwrap();
    mcp.send(&call_message(500, "skim_check", json!({})));
    std::thread::sleep(std::time::Duration::from_millis(300));
    let start = std::time::Instant::now();
    mcp.send(&call_message(501, "skim_discover", json!({"query": "a"})));
    let first = mcp.recv();
    assert_eq!(
        first["id"], 501,
        "the read overtook the blocked check: {first}"
    );
    assert!(!Mcp::is_error(&first), "{first}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "the read waited {:?}",
        start.elapsed()
    );
    held.execute_batch("ROLLBACK").unwrap();
    let check = mcp.recv();
    assert_eq!(check["id"], 500);
    assert!(!Mcp::is_error(&check), "{check}");
    assert_eq!(mcp.finish(), 0);
}

#[test]
fn more_requests_than_a_lane_holds_are_all_answered_and_shutdown_stays_clean() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    // checks all go to the writer lane, which holds a few and makes the rest wait for a place
    let n = 20;
    for i in 0..n {
        mcp.send(&call_message(600 + i, "skim_check", json!({})));
    }
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..n {
        let a = mcp.recv();
        assert!(!Mcp::is_error(&a), "{a}");
        seen.insert(a["id"].as_u64().unwrap());
    }
    assert_eq!(seen.len(), n as usize);
    // closing stdin with requests still in flight ends the server without a hang or a crash
    for i in 0..n {
        mcp.send(&call_message(700 + i, "skim_check", json!({})));
    }
    assert_eq!(mcp.finish(), 0);
}

#[test]
fn a_reader_follows_the_index_across_edits_and_never_answers_from_an_older_generation() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    for round in 0..4 {
        let name = format!("generationProbe{round}");
        std::fs::write(
            fx.root.join(format!("src/probe{round}.ts")),
            format!("export function {name}() {{ return {round}; }}\n"),
        )
        .unwrap();
        // the first read after the edit goes through the writer (the index is not current), the next ones from readers
        for _ in 0..3 {
            let text = Mcp::text(&mcp.call("skim_discover", json!({"query": name})));
            assert!(
                text.contains(&format!("src/probe{round}.ts:{name}")),
                "{text}"
            );
        }
        let slice = mcp.call(
            "skim_slice",
            json!({"target": format!("src/probe{round}.ts:{name}")}),
        );
        assert!(!Mcp::is_error(&slice), "{slice}");
    }
    assert_eq!(mcp.finish(), 0);
}

/// discover ranks symbols the same way through the CLI and the MCP server: one shared path.
#[test]
fn ranked_symbols_are_the_same_through_the_cli_and_the_server() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    for (query, first) in [
        ("cents total", None),
        ("saveOrder", Some("src/db.ts:saveOrder")),
        ("order", None),
        ("\"(*", None),
    ] {
        let served = mcp.call("skim_discover", json!({"query": query}));
        let cli = support::skim(&fx.root, &["discover", query, "--json"]);
        let printed: serde_json::Value = serde_json::from_str(&cli.stdout).unwrap();
        let data = &served["result"]["structuredContent"]["data"];
        assert_eq!(data["symbols"], printed["data"]["symbols"], "{query}");
        assert_eq!(
            data["symbolTotal"], printed["data"]["symbolTotal"],
            "{query}"
        );
        if let Some(f) = first {
            assert_eq!(data["symbols"][0]["target"], f, "{query}");
        }
    }
    let explored = mcp.call("skim_explore", json!({"query": "cents total"}));
    let cli = support::skim(&fx.root, &["explore", "cents total", "--json"]);
    let printed: serde_json::Value = serde_json::from_str(&cli.stdout).unwrap();
    // next steps are spelled per surface; the answer itself is one
    for key in ["title", "caveats", "data"] {
        assert_eq!(
            explored["result"]["structuredContent"][key], printed[key],
            "{key}"
        );
    }
    mcp.finish();
}

#[test]
fn a_server_started_on_an_index_of_another_build_rebuilds_it() {
    let fx = Fixture::new("app");
    let answers = |root: &std::path::Path| {
        let mut mcp = Mcp::start(root);
        mcp.initialize();
        let answers = ["skim_explore", "skim_check"].map(|tool| {
            let a = mcp.call(tool, json!({}));
            assert!(!Mcp::is_error(&a), "{tool}: {a}");
            a["result"]["content"].clone()
        });
        assert_eq!(mcp.finish(), 0);
        answers
    };
    let fresh = answers(&fx.root);
    let generation = stored_generation(&fx.root);
    support::age_index(&fx.root);
    assert_eq!(answers(&fx.root), fresh);
    assert!(stored_generation(&fx.root) > generation);
}
