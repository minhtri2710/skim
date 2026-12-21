//! Citation integrity through the binary: the CLI and MCP give the same citation objects for one target, and an edit
//! between calls is answered from the new text, also by a call that reuses sections sent before.

mod support;

use serde_json::{Value, json};
use support::{Fixture, Mcp, skim, write_file};

const RULES: &str = "export function lateFee(days: number): number {\n  if (days > 30) {\n    return 2500;\n  }\n  return 0;\n}\n";

fn project() -> Fixture {
    let fx = Fixture::new("app");
    write_file(&fx.root, "src/ledger/rules.ts", RULES);
    fx
}

#[test]
fn cli_and_mcp_carry_the_same_citations() {
    let fx = project();
    let cli = skim(
        &fx.root,
        &["context", "src/ledger/rules.ts:lateFee", "--json"],
    );
    assert_eq!(cli.code, 0, "{}", cli.stderr);
    let printed: Value = serde_json::from_str(&cli.stdout).unwrap();
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let a = mcp.call(
        "skim_context",
        json!({"target": "src/ledger/rules.ts:lateFee"}),
    );
    let structured = &a["result"]["structuredContent"];
    assert_eq!(structured["citations"], printed["citations"]);
    let c = &printed["citations"][0];
    assert_eq!(
        (&c["file"], &c["start"], &c["end"]),
        (&json!("src/ledger/rules.ts"), &json!(1), &json!(6))
    );
    assert_eq!(c["lines"][2], "    return 2500;");
    assert!(Mcp::text(&a).contains("3|     return 2500;"));
    mcp.finish();
}

#[test]
fn an_edit_between_calls_is_answered_from_the_new_text_also_with_reuse() {
    let fx = project();
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let first = mcp.call(
        "skim_explore",
        json!({"query": "src/ledger/rules.ts:lateFee", "reuse": true}),
    );
    assert!(Mcp::text(&first).contains("3|     return 2500;"));
    // same length, same span: only the text differs
    write_file(
        &fx.root,
        "src/ledger/rules.ts",
        &RULES.replace("2500", "9999"),
    );
    let again = mcp.call(
        "skim_explore",
        json!({"query": "src/ledger/rules.ts:lateFee", "reuse": true}),
    );
    let text = Mcp::text(&again);
    assert!(text.contains("3|     return 9999;"), "{text}");
    assert!(!text.contains("2500"), "{text}");
    assert_eq!(
        again["result"]["structuredContent"]["citations"][0]["lines"][2],
        "    return 9999;"
    );
    mcp.finish();
}

#[test]
fn a_cli_read_of_a_link_out_of_the_root_shows_nothing_of_it() {
    let fx = project();
    let outside = skim::tmpdir::TmpDir::canonical("cite-bin-outside");
    std::fs::write(
        outside.join("secret.ts"),
        "export const leak = \"OUTSIDE-CANARY\";\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.join("secret.ts"), fx.root.join("src/leak.ts")).unwrap();
    for args in [
        &["show", "src/leak.ts"][..],
        &["outline", "src/leak.ts"],
        &["discover", "OUTSIDE"],
        &["explore", "leak"],
        &["context", "src/leak.ts:leak"],
        &["refs", "src/leak.ts:leak"],
    ] {
        let r = skim(&fx.root, args);
        assert!(
            !r.stdout.contains("CANARY")
                && !r.stderr.contains("CANARY")
                && !r.stdout.contains(outside.to_str().unwrap()),
            "{args:?}: {} {}",
            r.stdout,
            r.stderr
        );
    }
}
