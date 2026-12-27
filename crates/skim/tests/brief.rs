//! A surgical brief, through the binary: what one symbol needs before it is changed (verified source, callers and
//! callees with link confidence, effects, entry points and tests that reach it, its peers and their norms, impact,
//! unknowns, expansion commands) in one answer that fits any budget, keeps the source the index holds and says it is
//! insufficient rather than drop the required evidence silently; the same on the CLI and as MCP's skim_context brief.

mod support;

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{Mcp, radar_jobs_ts, skim, write_file};

const SECTIONS: [&str; 10] = [
    "## Target",
    "## Source src/server.ts:",
    "## Callers (",
    "## Callees (",
    "## Effects",
    "## Entry points reaching it (",
    "## Tests (",
    "## Impact",
    "## Peers (",
    "## Unknown (",
];

fn tokens(s: &str) -> usize {
    s.encode_utf16().count().div_ceil(4)
}

/// The peer handlers of radar_jobs_ts, a save that writes a file, a test that calls save and a tsconfig with both.
fn project(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    radar_jobs_ts(&root);
    write_file(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\"},\"include\":[\"src\",\"test\"]}\n",
    );
    write_file(
        &root,
        "src/store.ts",
        "import * as fs from \"fs\";\nexport function validate(x: unknown): void {}\nexport function allowed(x: unknown): boolean {\n  return !!x;\n}\nexport function save(x: { id: string }, o: { retries?: number; timeout?: number }): unknown {\n  fs.writeFileSync(\"out/\" + x.id, JSON.stringify(x));\n  return x;\n}\n",
    );
    write_file(
        &root,
        "test/store.test.ts",
        "import { save } from \"../src/store\";\nexport function savesIt() {\n  return save({ id: \"a\" }, {});\n}\n",
    );
    root
}

fn file_lines(root: &std::path::Path, file: &str) -> Vec<String> {
    std::fs::read_to_string(root.join(file))
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

/// Every citation of an envelope holds the file's current lines at its range; the lines it holds.
fn cited_current(root: &std::path::Path, v: &Value) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for c in v["citations"].as_array().cloned().unwrap_or_default() {
        let file = file_lines(root, c["file"].as_str().unwrap());
        let start = c["start"].as_u64().unwrap() as usize;
        for (i, l) in c["lines"].as_array().unwrap().iter().enumerate() {
            assert_eq!(
                file[start + i - 1],
                l.as_str().unwrap(),
                "stale citation {c}"
            );
            out.push((start + i, l.as_str().unwrap().to_string()));
        }
    }
    out
}

fn numbered(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .filter_map(|l| {
            let (n, rest) = l.trim_start().split_once("| ")?;
            Some((n.parse().ok()?, rest.to_string()))
        })
        .collect()
}

fn insufficient(text: &str) -> bool {
    text.lines().any(|l| l.contains("insufficient"))
}

#[test]
fn a_brief_holds_what_a_change_needs_and_marks_hypotheses_and_unknowns() {
    let root = project("brief-whole");
    let r = skim(&root, &["context", "src/server.ts:unguarded", "--brief"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let t = &r.stdout;
    let mut at = 0;
    for s in SECTIONS {
        let i = t[at..].find(s).map(|i| at + i);
        assert!(i.is_some(), "{s} missing or out of order: {t}");
        at = i.unwrap();
    }
    // the whole function, as the file holds it
    let lines = file_lines(&root, "src/server.ts");
    let shown = numbered(t);
    assert!(
        !shown.is_empty() && shown.iter().all(|(n, l)| &lines[n - 1] == l),
        "{t}"
    );
    assert!(shown.iter().any(|(_, l)| l == "  allowed(req);"), "{t}");
    // the caller reached through the route registration is not certain, and says how sure it is
    let callers = &t[t.find("## Callers").unwrap()..t.find("## Callees").unwrap()];
    assert!(callers.contains("[confidence 0."), "{callers}");
    // the effect reached through save, the unresolved call as an unknown, the peers' norm it breaks as a hypothesis
    assert!(t.contains("fs-write writeFile"), "{t}");
    let unknown = &t[t.find("## Unknown").unwrap()..t.find("Next:").unwrap()];
    assert!(unknown.contains("res.json"), "{unknown}");
    let peers = &t[t.find("## Peers").unwrap()..t.find("## Unknown").unwrap()];
    assert!(
        peers.contains("guard src/store.ts:save without a guard")
            && peers.contains("a hypothesis, not a finding"),
        "{peers}"
    );
    assert!(
        t.contains("skim slice src/server.ts:unguarded --forward --effects"),
        "{t}"
    );

    // save: the test reaching it, the handlers' entry points, and no peer group so no convention known
    let r = skim(
        &root,
        &["context", "src/store.ts:save", "--brief", "--json"],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let d = &v["data"];
    assert_eq!(d["kind"], "brief");
    assert_eq!(
        d["contract"]["tests"]["reaching"]["items"],
        json!(["test/store.test.ts:savesIt (depth 1)"])
    );
    assert_eq!(d["contract"]["reachedFrom"]["total"], 6, "{d}");
    assert_eq!(d["peers"]["groups"], json!([]));
    assert!(
        d["unknown"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u.as_str().unwrap().starts_with("conventions:")),
        "{d}"
    );
    assert!(cited_current(&root, &v).len() == 4, "{v}");
}

#[test]
fn every_budget_bounds_the_brief_on_both_surfaces_and_keeps_the_signature_or_says_insufficient() {
    let root = project("brief-budget");
    let target = "src/server.ts:unguarded";
    let lines = file_lines(&root, "src/server.ts");
    let signature = (46, lines[45].clone());
    assert!(signature.1.starts_with("export function unguarded"));
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let mut kept_at = Vec::new();
    for budget in [200usize, 300, 400, 600, 1024, 2048] {
        let b = budget.to_string();
        let text = skim(&root, &["context", target, "--brief", "--budget", &b]);
        let json = skim(
            &root,
            &["context", target, "--brief", "--budget", &b, "--json"],
        );
        assert_eq!((text.code, json.code), (0, 0), "{budget}");
        let v: Value = serde_json::from_str(&json.stdout).unwrap();
        let a = mcp.call(
            "skim_context",
            json!({"target": target, "brief": true, "budget": budget}),
        );
        assert!(!Mcp::is_error(&a), "{a}");
        let mtext = Mcp::text(&a);
        let structured = &a["result"]["structuredContent"];
        assert!(tokens(&text.stdout) <= budget, "cli {budget}");
        assert!(tokens(&json.stdout) <= budget, "json {budget}");
        assert!(tokens(&mtext) <= budget, "mcp {budget}");
        assert!(
            tokens(&serde_json::to_string(structured).unwrap()) <= budget,
            "structured {budget}"
        );
        for (surface, t) in [("cli", &text.stdout), ("mcp", &mtext)] {
            let shown = numbered(t);
            assert!(
                shown.iter().all(|(n, l)| &lines[n - 1] == l),
                "{surface} {budget}: {t}"
            );
            // what is left out is said: a brief without its signature line is insufficient
            assert!(
                shown.contains(&signature) || insufficient(t),
                "{surface} {budget}: {t}"
            );
            if budget >= 300 {
                assert!(
                    shown.contains(&signature) && !insufficient(t),
                    "{surface} {budget}: {t}"
                );
            }
        }
        for s in [&v, structured] {
            let c = cited_current(&root, s);
            assert!(c.is_empty() || c.contains(&signature), "{budget}: {s}");
        }
        assert_eq!(cited_current(&root, &v), numbered(&text.stdout), "{budget}");
        if !insufficient(&text.stdout) {
            kept_at.push(budget);
        }
    }
    // a budget the size of the whole brief leaves it whole
    assert_eq!(kept_at, [300, 400, 600, 1024, 2048]);
    let whole = skim(&root, &["context", target, "--brief"]).stdout;
    let at_size = skim(
        &root,
        &[
            "context",
            target,
            "--brief",
            "--budget",
            &tokens(&whole).to_string(),
        ],
    )
    .stdout;
    assert_eq!(at_size, whole);
    // MCP and CLI agree on the brief's data, and the brief is an option of an existing tool: still ten tools
    let a = mcp.call("skim_context", json!({"target": target, "brief": true}));
    let d = &a["result"]["structuredContent"]["data"];
    let v: Value =
        serde_json::from_str(&skim(&root, &["context", target, "--brief", "--json"]).stdout)
            .unwrap();
    assert_eq!(d, &v["data"]);
    assert_eq!(d["peers"]["candidates"][0]["status"], "supported", "{d}");
    let tools = mcp.request("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 10);
    let context = tools.iter().find(|t| t["name"] == "skim_context").unwrap();
    assert_eq!(
        context["inputSchema"]["properties"]["brief"]["type"],
        "boolean"
    );
    assert_eq!(mcp.finish(), 0);
}

/// Reaching a function is not testing it: the note is said once, and stays with the list under every budget.
#[test]
fn listed_reaching_tests_are_said_to_be_no_proof_under_every_budget() {
    let root = project("reach-note");
    let note = "reaching it is no proof they would fail if it broke";
    let listed = "savesIt (depth 1)";
    for command in [
        vec!["contract", "src/store.ts:save"],
        vec!["context", "src/store.ts:save", "--brief"],
    ] {
        let mut outlived = false;
        for json in [false, true] {
            let mut args = command.clone();
            if json {
                args.push("--json");
            }
            let whole = skim(&root, &args).stdout;
            assert!(whole.contains(listed), "{args:?}: {whole}");
            assert_eq!(whole.matches(note).count(), 1, "{args:?}: {whole}");
            for share in [40, 60, 70, 80, 90, 97] {
                let budget = (tokens(&whole) * share / 100).max(50);
                let b = budget.to_string();
                let mut args = args.clone();
                args.extend(["--budget", &b]);
                let cut = skim(&root, &args).stdout;
                assert!(tokens(&cut) <= budget, "{args:?}: {cut}");
                assert!(
                    !cut.contains(listed) || cut.contains(note),
                    "{args:?}: {cut}"
                );
                outlived |= cut != whole && cut.contains(listed);
            }
        }
        assert!(outlived, "{command:?}: no cut answer kept the list");
    }
    // no test listed, nothing to qualify
    let none = skim(&root, &["contract", "src/server.ts:unguarded"]).stdout;
    assert!(
        none.contains("## Tests (0)") && !none.contains(note),
        "{none}"
    );
}

#[test]
fn an_edited_file_is_cited_as_it_is_now() {
    let root = project("brief-edit");
    let target = "src/server.ts:unguarded";
    assert_eq!(skim(&root, &["context", target, "--brief"]).code, 0);
    let server = std::fs::read_to_string(root.join("src/server.ts")).unwrap();
    write_file(
        &root,
        "src/server.ts",
        &format!("// moved down\n\n{server}"),
    );
    let r = skim(&root, &["context", target, "--brief", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let c = cited_current(&root, &v);
    assert_eq!(c.first().map(|c| c.0), Some(48), "{v}");
}

#[test]
fn a_python_brief_finds_its_guard_test_and_effect() {
    let root = TmpDir::canonical("brief-py");
    write_file(&root, "pyproject.toml", "[project]\nname = \"app\"\n");
    write_file(
        &root,
        "app/store.py",
        "from urllib.request import urlopen\n\n\ndef remove(path):\n    if not path:\n        raise ValueError(\"path\")\n    return urlopen(\"https://a.invalid/\" + path)\n",
    );
    write_file(
        &root,
        "app/api.py",
        "from app.store import remove\n\n\ndef purge(name):\n    remove(\"cache/\" + name)\n",
    );
    write_file(
        &root,
        "tests/test_api.py",
        "from app.api import purge\n\n\ndef test_purge():\n    purge(\"x\")\n",
    );
    let r = skim(&root, &["context", "app/store.py:remove", "--brief"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let t = &r.stdout;
    assert!(t.contains("## Source app/store.py:4-7"), "{t}");
    assert!(t.contains("app/api.py:purge"), "{t}");
    assert!(t.contains("tests/test_api.py:test_purge"), "{t}");
    assert!(t.contains("own: http-out request"), "{t}");
    assert!(
        numbered(t).contains(&(6, "        raise ValueError(\"path\")".into())),
        "{t}"
    );
}
