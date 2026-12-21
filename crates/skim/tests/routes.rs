//! Query routing of explore and discover: each answer says how the query was read (data.route {class, strategy,
//! fallback?}), from the query and the index alone; a target or a file is answered directly, a name or literal by the
//! ranked search without the repo map, a description by the search with the map; CLI and MCP route alike.

mod support;

use std::path::Path;

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{Mcp, skim, write_file};

fn repo(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    write_file(&root, "package.json", "{}\n");
    write_file(
        &root,
        "README.md",
        "# fees\n\nlate fees grow with the days overdue\n",
    );
    write_file(
        &root,
        "src/fees.ts",
        "export function lateFee(days: number): number {\n  if (days > 30) {\n    return 2500;\n  }\n  return 0;\n}\n\nexport function feeTable(): number[] {\n  return [lateFee(1)];\n}\n",
    );
    write_file(
        &root,
        "src/a.ts",
        "export function dup(): number {\n  return 1;\n}\n",
    );
    write_file(
        &root,
        "src/b.ts",
        "export function dup(): number {\n  return 2;\n}\n",
    );
    write_file(
        &root,
        ".skim-rules.yaml",
        "terms:\n  - {phrase: penalty, targets: ['src/fees.ts:lateFee']}\n  - {phrase: twins, targets: ['src/a.ts:dup', 'src/b.ts:dup']}\n",
    );
    let r = skim(&root, &["index"]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    root
}

fn json_of(root: &Path, args: &[&str]) -> (i32, Value) {
    let mut all = args.to_vec();
    all.push("--json");
    let r = skim(root, &all);
    assert!(r.code < 2, "{args:?}: {}{}", r.stdout, r.stderr);
    (r.code, serde_json::from_str(&r.stdout).unwrap())
}

fn route(class: &str, strategy: &str) -> Value {
    json!({"class": class, "strategy": strategy})
}

#[test]
fn explore_routes_each_query_class_and_says_why_it_fell_back() {
    let root = repo("routes-explore");
    let parts = |v: &Value| -> Vec<String> {
        v["data"]["parts"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    // a canonical target or a line of an indexed file: the symbol's context, nothing searched
    for q in ["src/fees.ts:lateFee", "src/fees.ts:2"] {
        let (_, v) = json_of(&root, &["explore", q]);
        assert_eq!(v["data"]["route"], route("target", "direct"), "{q}");
        assert_eq!(v["title"], "explore src/fees.ts:lateFee", "{q}");
        assert_eq!(parts(&v), ["context"], "{q}");
    }
    // a line of a file without indexed symbols: its verified lines, as show reads them
    let (_, v) = json_of(&root, &["explore", "README.md:3"]);
    assert_eq!(
        v["data"]["route"],
        json!({"class": "target", "strategy": "direct", "fallback": "README.md has no indexed symbols: its text is shown"})
    );
    assert_eq!(
        v["citations"][0]["lines"],
        json!(["late fees grow with the days overdue"])
    );
    // a workspace file: its brief, the same as the brief of that scope
    let (_, v) = json_of(&root, &["explore", "src/fees.ts"]);
    assert_eq!(v["data"]["route"], route("file", "direct"));
    let (_, scoped) = json_of(&root, &["explore", "--scope", "src/fees.ts"]);
    assert_eq!(v["data"]["parts"], scoped["data"]["parts"]);
    assert_eq!(v["citations"], scoped["citations"]);
    // a name, and a declared term of one target: direct; a term of several: its targets beside the search
    let (_, v) = json_of(&root, &["explore", "lateFee"]);
    assert_eq!(v["data"]["route"], route("name", "direct"));
    let (_, v) = json_of(&root, &["explore", "penalty"]);
    assert_eq!(v["data"]["route"], route("term", "direct"));
    assert_eq!(v["data"]["resolvedBy"]["via"], "declared-term");
    let (_, v) = json_of(&root, &["explore", "twins"]);
    assert_eq!(v["data"]["route"], route("term", "term"));
    // a name of several symbols: none chosen, searched without the map
    let (_, v) = json_of(&root, &["explore", "dup"]);
    assert_eq!(
        v["data"]["route"],
        json!({"class": "name", "strategy": "lexical", "fallback": "\"dup\" names 2 symbols; none is chosen"})
    );
    assert!(!parts(&v).contains(&"map".to_string()), "{:?}", parts(&v));
    // an identifier no symbol has, and a literal: the ranked search alone
    let (_, v) = json_of(&root, &["explore", "fee"]);
    assert_eq!(
        v["data"]["route"],
        json!({"class": "identifier", "strategy": "lexical", "fallback": "no symbol is named \"fee\" or a declared term"})
    );
    assert!(!parts(&v).contains(&"map".to_string()), "{:?}", parts(&v));
    let (_, v) = json_of(&root, &["explore", "days > 30"]);
    assert_eq!(v["data"]["route"], route("literal", "lexical"));
    assert!(
        v["data"]["parts"]["discover"]["text"][0]["target"] == "src/fees.ts:2",
        "{}",
        v["data"]["parts"]["discover"]
    );
    // a description: the search, the best matches and the repo map around them
    let (_, v) = json_of(&root, &["explore", "late fee table"]);
    assert_eq!(v["data"]["route"], route("natural", "hybrid"));
    assert!(parts(&v).contains(&"map".to_string()), "{:?}", parts(&v));
}

#[test]
fn discover_answers_a_target_directly_and_searches_anything_else() {
    let root = repo("routes-discover");
    for q in ["src/fees.ts:lateFee", "src/fees.ts:3"] {
        let (code, v) = json_of(&root, &["discover", q]);
        assert_eq!(code, 0, "{q}");
        assert_eq!(v["data"]["route"], route("target", "direct"), "{q}");
        assert_eq!(v["data"]["symbols"][0]["target"], "src/fees.ts:lateFee");
        assert_eq!(v["data"]["symbolTotal"], 1);
        assert_eq!(v["data"]["text"], json!([]));
    }
    // the target syntax that names no single symbol is searched, saying why
    let (_, v) = json_of(&root, &["discover", "src/fees.ts:late"]);
    assert_eq!(v["data"]["route"]["strategy"], "lexical");
    assert!(
        v["data"]["route"]["fallback"]
            .as_str()
            .unwrap()
            .contains("no symbol \"late\" in src/fees.ts"),
        "{}",
        v["data"]["route"]
    );
    let (_, v) = json_of(
        &root,
        &["discover", "src/fees.ts:lateFee", "--scope", "README.md"],
    );
    assert_eq!(
        v["data"]["route"]["fallback"],
        "src/fees.ts:lateFee lies outside the scope README.md"
    );
    let (_, v) = json_of(
        &root,
        &["discover", "src/fees.ts:lateFee", "--in", "comments"],
    );
    assert_eq!(
        v["data"]["route"]["fallback"],
        "--in comments searches lines, not symbols"
    );
    for (q, want) in [
        ("lateFee", route("identifier", "lexical")),
        ("penalty", route("term", "term")),
        ("days > 30", route("literal", "lexical")),
        ("late fee table", route("natural", "lexical")),
    ] {
        assert_eq!(
            json_of(&root, &["discover", q]).1["data"]["route"],
            want,
            "{q}"
        );
    }
    let (_, v) = json_of(&root, &["discover", "--regex", "late\\w+"]);
    assert_eq!(v["data"]["route"], route("regex", "regex"));
}

#[test]
fn the_cli_and_the_server_route_alike() {
    let root = repo("routes-parity");
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    for (tool, cmd, q) in [
        ("skim_explore", "explore", "src/fees.ts:lateFee"),
        ("skim_explore", "explore", "README.md:3"),
        ("skim_explore", "explore", "dup"),
        ("skim_explore", "explore", "fee"),
        ("skim_explore", "explore", "late fee table"),
        ("skim_discover", "discover", "src/fees.ts:2"),
        ("skim_discover", "discover", "late fee table"),
    ] {
        let a = mcp.call(tool, json!({"query": q}));
        assert!(!Mcp::is_error(&a), "{q}: {}", Mcp::text(&a));
        let served = &a["result"]["structuredContent"];
        let (_, printed) = json_of(&root, &[cmd, q]);
        assert_eq!(served["data"]["route"], printed["data"]["route"], "{q}");
        assert_eq!(served["data"], printed["data"], "{q}");
        assert_eq!(served["citations"], printed["citations"], "{q}");
    }
    mcp.finish();
}
