//! Evidence under a budget, through the binary: a budget keeps the guard in the middle of a long function, the "none"
//! that answers a callers question and the steps of a path before any optional line; text and structured answers keep
//! the same source lines; what is left out is counted with the command that shows it; a budget that cannot hold the
//! required evidence says the answer is insufficient instead of passing a part as the whole. Sizes are of what a
//! surface sends: the CLI's raw stdout (indented JSON and the final newline included) and MCP's text and
//! structuredContent as they arrive, each counted on its own as ceil(UTF-16 units / 4).

mod support;

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{Mcp, skim, write_file};

const BUDGETS: [usize; 7] = [200, 250, 300, 400, 800, 1200, 2048];

fn tokens(s: &str) -> usize {
    s.encode_utf16().count().div_ceil(4)
}

/// The tokens of the structuredContent of an MCP answer, as the server put it on the wire (compact JSON, keys in the
/// order sent).
fn structured_tokens(answer: &Value) -> usize {
    tokens(&serde_json::to_string(&answer["result"]["structuredContent"]).unwrap())
}

fn guard_project(label: &str) -> (TmpDir, Vec<String>) {
    let root = TmpDir::canonical(label);
    write_file(&root, "package.json", "{}\n");
    let mut lines: Vec<String> = vec![
        "export const LIMIT = 100;".into(),
        "export const audit: string[] = [];".into(),
        "".into(),
        "export function approve(req: { id: string; amount: number; by?: string }): string {"
            .into(),
    ];
    for i in 1..=30 {
        lines.push(format!("  audit.push(\"étape {i}\t– {{\\\"\" + req.id);"));
    }
    lines.push("  if (req.amount > LIMIT && !req.by) {".into());
    lines.push("    throw new Error(\"über Limit: zweite Freigabe nötig 🔒\");".into());
    lines.push("  }".into());
    for i in 31..=60 {
        lines.push(format!("  audit.push(\"étape {i}\t– {{\\\"\" + req.id);"));
    }
    lines.push("  return \"ok \" + req.id;".into());
    lines.push("}".into());
    lines.push("".into());
    lines.push("export function lonely(x: number): number {".into());
    lines.push("  return x * 2;".into());
    lines.push("}".into());
    write_file(&root, "src/refund.ts", &(lines.join("\n") + "\n"));
    write_file(
        &root,
        "src/api.ts",
        "import { approve } from \"./refund\";\n\nexport function handle(id: string): string {\n  return approve({ id, amount: 5 });\n}\n",
    );
    (root, lines)
}

/// Lines (1-based) of the guard: the if and its throw.
const GUARD: [usize; 2] = [35, 36];

/// The parsed envelope and the tokens of the raw stdout that carried it.
fn cli_json(root: &std::path::Path, args: &[&str]) -> (Value, usize) {
    let mut all = args.to_vec();
    all.push("--json");
    let r = skim(root, &all);
    assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    (v, tokens(&r.stdout))
}

/// The "N| text" lines of a text answer.
fn numbered(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .filter_map(|l| {
            let (n, rest) = l.trim_start().split_once("| ")?;
            Some((n.parse().ok()?, rest.to_string()))
        })
        .collect()
}

/// (line, text) of every line the citations of an envelope hold.
fn cited(v: &Value) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for c in v["citations"].as_array().cloned().unwrap_or_default() {
        let start = c["start"].as_u64().unwrap() as usize;
        assert_eq!(
            c["end"].as_u64().unwrap() as usize,
            start + c["lines"].as_array().unwrap().len() - 1,
            "{c}"
        );
        for (i, l) in c["lines"].as_array().unwrap().iter().enumerate() {
            out.push((start + i, l.as_str().unwrap().to_string()));
        }
    }
    out
}

fn insufficient(text: &str) -> bool {
    text.lines().any(|l| l.contains("insufficient"))
}

#[test]
fn the_guard_in_the_middle_survives_every_budget_in_text_and_json_on_both_surfaces() {
    let (root, lines) = guard_project("budget-guard");
    let guard: Vec<(usize, String)> = GUARD.iter().map(|&n| (n, lines[n - 1].clone())).collect();
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    for budget in BUDGETS {
        let b = budget.to_string();
        let text = skim(&root, &["context", "src/refund.ts:approve", "--budget", &b]).stdout;
        let (v, json_tokens) =
            cli_json(&root, &["context", "src/refund.ts:approve", "--budget", &b]);
        let a = mcp.call(
            "skim_context",
            json!({"target": "src/refund.ts:approve", "budget": budget}),
        );
        let mtext = Mcp::text(&a);
        let structured = &a["result"]["structuredContent"];
        for (surface, t) in [("cli", &text), ("mcp", &mtext)] {
            assert!(
                tokens(t) <= budget,
                "{surface} {budget}: {} tokens",
                tokens(t)
            );
            assert!(!insufficient(t), "{surface} {budget}: {t}");
            let shown = numbered(t);
            for g in &guard {
                assert!(shown.contains(g), "{surface} {budget}: {t}");
            }
            // every numbered line is the file's own, and the omitted ranges with them cover the function exactly
            for (n, l) in &shown {
                assert_eq!(&lines[n - 1], l, "{surface} {budget}");
            }
            let mut covered: Vec<usize> = shown.iter().map(|(n, _)| *n).collect();
            for l in t.lines() {
                if let Some(r) = l
                    .strip_prefix("... ")
                    .and_then(|r| r.split_once(" lines omitted ("))
                {
                    let (a, rest) = r.1.split_once('-').unwrap();
                    let (z, cmd) = rest.split_once("): ").unwrap();
                    let (a, z): (usize, usize) = (a.parse().unwrap(), z.parse().unwrap());
                    assert_eq!(r.0.parse::<usize>().unwrap(), z - a + 1, "{l}");
                    let want = if surface == "cli" {
                        format!("skim show src/refund.ts:{a}-{z}")
                    } else {
                        format!("skim_show {{\"targets\":\"src/refund.ts:{a}-{z}\"}}")
                    };
                    assert_eq!(cmd, want, "{l}");
                    covered.extend(a..=z);
                }
            }
            covered.sort_unstable();
            assert_eq!(
                covered,
                (4..=69).collect::<Vec<_>>(),
                "{surface} {budget}: {t}"
            );
        }
        // each surface's structured answer holds the very lines its own text shows, and only those (each fits its own
        // measure: MCP's Next and omission lines are longer, so the two may keep different optional lines)
        assert!(json_tokens <= budget, "json {budget}: {json_tokens}");
        assert!(structured_tokens(&a) <= budget, "structured {budget}");
        for (surface, s, t) in [("cli", &v, &text), ("mcp", structured, &mtext)] {
            let c = cited(s);
            assert_eq!(c, numbered(t), "{surface} {budget}");
            for g in &guard {
                assert!(c.contains(g), "{surface} json {budget}: {s}");
            }
        }
    }
    // no budget: the whole function, as one citation
    let (full, _) = cli_json(&root, &["context", "src/refund.ts:approve"]);
    assert_eq!(cited(&full).len(), 66);
    mcp.finish();
}

/// Each surface's own output, measured as sent: every budget bounds it, a budget at its whole size leaves it byte for
/// byte whole, one token less compacts it, and a budget below the smallest is refused. The CLI's JSON is indented
/// while that fits; between its compact and its indented size it is the same envelope printed compact.
#[test]
fn every_surface_fits_what_it_sends_and_is_untouched_at_its_own_size() {
    let (root, _) = guard_project("budget-raw");
    let target = "src/refund.ts:approve";
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let cli = |budget: Option<usize>, json: bool| {
        let b = budget.map(|b| b.to_string());
        let mut args = vec!["context", target];
        if let Some(b) = &b {
            args.extend(["--budget", b.as_str()]);
        }
        if json {
            args.push("--json");
        }
        let r = skim(&root, &args);
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
        r.stdout
    };
    let mut call = |budget: Option<usize>| {
        let mut a = json!({"target": target});
        if let Some(b) = budget {
            a["budget"] = json!(b);
        }
        mcp.call("skim_context", a)
    };
    let text = cli(None, false);
    let json = cli(None, true);
    assert!(json.starts_with("{\n  \"title\"") && json.ends_with("}\n"));
    let envelope: Value = serde_json::from_str(&json).unwrap();
    let compact = tokens(&format!("{}\n", serde_json::to_string(&envelope).unwrap()));
    let whole = call(None);
    let (mtext, structured) = (
        Mcp::text(&whole),
        whole["result"]["structuredContent"].clone(),
    );
    assert!(text.ends_with('\n') && !mtext.ends_with('\n'));
    let sizes = [
        ("cli text", tokens(&text)),
        ("cli json", tokens(&json)),
        ("mcp text", tokens(&mtext)),
        ("mcp structured", structured_tokens(&whole)),
    ];
    let mut budgets: Vec<usize> = BUDGETS.to_vec();
    budgets.push(50);
    for n in sizes.iter().map(|s| s.1).chain([compact]) {
        budgets.extend([n - 1, n, n + 1]);
    }
    budgets.sort_unstable();
    budgets.dedup();
    for budget in budgets {
        let a = call(Some(budget));
        let got = [
            ("cli text", cli(Some(budget), false), &text),
            ("cli json", cli(Some(budget), true), &json),
            ("mcp text", Mcp::text(&a), &mtext),
        ];
        for (surface, out, unbudgeted) in &got {
            let n = sizes.iter().find(|s| s.0 == *surface).unwrap().1;
            assert!(
                tokens(out) <= budget,
                "{surface} {budget}: {} tokens",
                tokens(out)
            );
            assert_eq!(
                out == *unbudgeted,
                budget >= n,
                "{surface} {budget} (whole: {n})"
            );
        }
        let cli_json = &got[1].1;
        assert_eq!(
            serde_json::from_str::<Value>(cli_json).unwrap() == envelope,
            budget >= compact,
            "cli json {budget} (compact whole: {compact})"
        );
        // the whole envelope is indented exactly when that fits; a compacted one when its own indented form fits
        let pretty = format!(
            "{}\n",
            serde_json::to_string_pretty(&serde_json::from_str::<Value>(cli_json).unwrap())
                .unwrap()
        );
        assert_eq!(
            cli_json.starts_with("{\n"),
            tokens(&pretty) <= budget,
            "{cli_json}"
        );
        let n = sizes[3].1;
        assert!(structured_tokens(&a) <= budget, "mcp structured {budget}");
        assert_eq!(
            a["result"]["structuredContent"] == structured,
            budget >= n,
            "mcp structured {budget} (whole: {n})"
        );
    }
    // the smallest budget either surface accepts is MIN_BUDGET (50): below it nothing fits an insufficient answer
    let r = skim(&root, &["context", target, "--budget", "49", "--json"]);
    assert_eq!(r.code, 2);
    assert_eq!(
        r.stderr.lines().next(),
        Some("skim: --budget must be at least 50")
    );
    assert!(r.stdout.is_empty());
    let low = call(Some(49));
    assert!(Mcp::is_error(&low));
    assert!(
        Mcp::text(&low).ends_with("Too small: expected number to be >=50 at budget"),
        "{low}"
    );
    mcp.finish();
}

#[test]
fn a_budget_below_the_required_evidence_says_insufficient_and_claims_nothing_it_left_out() {
    let (root, _) = guard_project("budget-tiny");
    for budget in ["60", "100", "120"] {
        let text = skim(
            &root,
            &["context", "src/refund.ts:approve", "--budget", budget],
        )
        .stdout;
        assert!(tokens(&text) <= budget.parse().unwrap(), "{text}");
        assert!(insufficient(&text), "{budget}: {text}");
        assert!(
            !numbered(&text).iter().any(|(n, _)| GUARD.contains(n)),
            "{text}"
        );
        let (v, t) = cli_json(
            &root,
            &["context", "src/refund.ts:approve", "--budget", budget],
        );
        assert!(t <= budget.parse().unwrap());
        let caveats = v["caveats"].to_string();
        assert!(caveats.contains("insufficient"), "{budget}: {v}");
        assert!(!cited(&v).iter().any(|(n, _)| GUARD.contains(n)), "{v}");
        // a section left out has no claim in the answer
        for c in v["claims"].as_array().cloned().unwrap_or_default() {
            let title = c["section"].as_str().unwrap();
            assert!(
                text.contains(&format!("## {title}")),
                "{budget}: {title} claimed but not shown: {text}"
            );
        }
    }
}

#[test]
fn a_callers_none_and_the_path_steps_outlast_every_optional_line() {
    let (root, _) = guard_project("budget-none");
    for budget in ["120", "160", "200", "400"] {
        let text = skim(
            &root,
            &["explore", "src/refund.ts:lonely", "--budget", budget],
        )
        .stdout;
        assert!(tokens(&text) <= budget.parse().unwrap());
        let callers: Vec<&str> = text
            .lines()
            .skip_while(|l| !l.starts_with("## context: Callers"))
            .skip(1)
            .take_while(|l| !l.is_empty())
            .collect();
        assert!(!insufficient(&text), "{budget}: {text}");
        assert_eq!(callers, ["none in the project"], "{budget}: {text}");
    }
    let text = skim(
        &root,
        &[
            "query",
            "path",
            "src/api.ts:handle",
            "src/refund.ts:approve",
            "--budget",
            "60",
        ],
    )
    .stdout;
    assert!(tokens(&text) <= 60);
    assert!(
        text.contains("src/api.ts:handle") && text.contains("-> src/refund.ts:approve"),
        "{text}"
    );
}

/// A project for the budget matrix: a call path whose service step matches two routes (counterevidence: the path is
/// only partial), and a long function with a guard, then effects in the middle of its body.
fn matrix_project(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    write_file(&root, "package.json", "{}\n");
    write_file(
        &root,
        "skim.workspace.yaml",
        "projects:\n  - { name: front, path: front }\n  - { name: twin1, path: twin1 }\n  - { name: twin2, path: twin2 }\n",
    );
    write_file(
        &root,
        "front/package.json",
        "{\"name\":\"front\",\"dependencies\":{\"axios\":\"1\"}}\n",
    );
    write_file(
        &root,
        "front/src/api.ts",
        "import axios from \"axios\";\n\nexport async function start(id: string): Promise<void> {\n  await stepA(id);\n}\n\nasync function stepA(id: string): Promise<void> {\n  await stepB(id + \"-a\");\n}\n\nasync function stepB(id: string): Promise<void> {\n  await send(id + \"-b\");\n}\n\nasync function send(id: string): Promise<void> {\n  await axios.post(\"/dup\", { id });\n}\n",
    );
    for t in ["twin1", "twin2"] {
        write_file(
            &root,
            &format!("{t}/pyproject.toml"),
            &format!("[project]\nname = \"{t}\"\n"),
        );
        write_file(&root, &format!("{t}/app/__init__.py"), "");
        write_file(
            &root,
            &format!("{t}/app/main.py"),
            &format!(
                "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/dup\")\ndef dup_{t}(req: dict):\n    rid = req[\"id\"]\n    if not rid:\n        raise ValueError(\"no id\")\n    persist_{t}(rid)\n    return {{}}\n\n\ndef persist_{t}(rid):\n    with open(\"/tmp/out-\" + rid, \"w\") as f:\n        f.write(rid)\n"
            ),
        );
    }
    let mut pay = vec![
        "import * as fs from \"fs\";".to_string(),
        "".into(),
        "export const LIMIT = 100;".into(),
        "export const audit: string[] = [];".into(),
        "".into(),
        "export async function settle(req: { id: string; amount: number; by?: string }): Promise<string> {".into(),
    ];
    for i in 1..=12 {
        pay.push(format!("  audit.push(\"before {i} \" + req.id);"));
    }
    pay.push("  if (req.amount > LIMIT && !req.by) {".into());
    pay.push("    throw new Error(\"needs approver\");".into());
    pay.push("  }".into());
    for i in 1..=12 {
        pay.push(format!("  audit.push(\"middle {i} \" + req.id);"));
    }
    pay.push("  fs.writeFileSync(\"/tmp/ledger/\" + req.id, JSON.stringify(req));".into());
    for i in 1..=12 {
        pay.push(format!("  audit.push(\"after {i} \" + req.id);"));
    }
    pay.push("  return \"ok \" + req.id;".into());
    pay.push("}".into());
    write_file(&root, "front/src/pay.ts", &(pay.join("\n") + "\n"));
    root
}

/// Line of the effect in the middle of settle, and of its guard.
const MIDDLE_EFFECT: usize = 34;
const PAY_GUARD: usize = 19;

/// Checks a budgeted data value against the whole one: every element kept is a whole element of the whole data (in
/// order, its own arrays checked the same way), every element left out of an array is counted in omitted at that
/// array's pointer, and every other value is the whole one's. Returns the elements left out.
fn whole_or_counted(full: &Value, cut: &Value, at: &str, omitted: &Value) -> usize {
    match (full, cut) {
        (Value::Array(f), Value::Array(c)) => {
            let mut j = 0;
            let mut left = 0;
            for (i, x) in c.iter().enumerate() {
                // the kept element is the first whole element at or after j that it is a cut of
                let k = (j..f.len())
                    .find(|&k| same_kind(&f[k], x))
                    .unwrap_or_else(|| {
                        panic!("{at}/{i}: {x} is no element of {}", Value::Array(f.clone()))
                    });
                left += whole_or_counted(&f[k], x, &format!("{at}/{i}"), omitted);
                j = k + 1;
            }
            let counted: u64 = omitted
                .as_array()
                .map(|o| {
                    o.iter()
                        .filter(|e| e["at"] == at)
                        .map(|e| e["items"].as_u64().unwrap())
                        .sum()
                })
                .unwrap_or(0);
            assert_eq!(
                (f.len() - c.len()) as u64,
                counted,
                "{at}: left out {} counted {counted}",
                f.len() - c.len()
            );
            left + f.len() - c.len()
        }
        (Value::Object(f), Value::Object(c)) => {
            assert_eq!(
                f.keys().collect::<Vec<_>>(),
                c.keys().collect::<Vec<_>>(),
                "{at}"
            );
            f.iter()
                .map(|(k, v)| {
                    let p = format!("{at}/{}", k.replace('~', "~0").replace('/', "~1"));
                    whole_or_counted(v, &c[k], &p, omitted)
                })
                .sum()
        }
        _ => {
            assert_eq!(full, cut, "{at}: a value cut");
            0
        }
    }
}

/// Whether cut is full with some of its inner elements left out: the same scalars, keys and order.
fn same_kind(full: &Value, cut: &Value) -> bool {
    match (full, cut) {
        (Value::Array(f), Value::Array(c)) => {
            let mut j = 0;
            c.iter()
                .all(|x| match (j..f.len()).find(|&k| same_kind(&f[k], x)) {
                    Some(k) => {
                        j = k + 1;
                        true
                    }
                    None => false,
                })
        }
        (Value::Object(f), Value::Object(c)) => {
            f.keys().eq(c.keys()) && f.iter().all(|(k, v)| same_kind(v, &c[k]))
        }
        _ => full == cut,
    }
}

/// The claims of an envelope by section.
fn claim_map(v: &Value) -> Vec<(String, String)> {
    v["claims"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            (
                c["section"].as_str().unwrap().to_string(),
                c["status"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// One budgeted envelope against the unbudgeted one: within the budget; data whole or counted, or withheld with an
/// insufficient caveat and no claim; claims only of shown sections, with the unbudgeted status; no source line cited
/// twice.
fn coherent(what: &str, budget: usize, full: &Value, v: &Value, tokens_sent: usize) {
    assert!(
        tokens_sent <= budget,
        "{what} {budget}: {tokens_sent} tokens"
    );
    let caveats = v["caveats"].to_string();
    if v["data"].is_null() {
        assert!(
            caveats.contains("insufficient"),
            "{what} {budget}: data withheld silently: {v}"
        );
        assert!(
            v["claims"].is_null(),
            "{what} {budget}: claims without their data: {v}"
        );
    } else {
        whole_or_counted(&full["data"], &v["data"], "", &v["omitted"]);
    }
    let whole = claim_map(full);
    for c in claim_map(v) {
        assert!(
            whole.contains(&c),
            "{what} {budget}: claim {c:?} not the unbudgeted one {whole:?}"
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    for (n, l) in cited(v) {
        assert!(
            seen.insert(n),
            "{what} {budget}: line {n} cited twice ({l})"
        );
    }
}

#[test]
fn every_budget_keeps_whole_semantic_groups_or_says_insufficient_on_both_surfaces() {
    let root = matrix_project("budget-matrix");
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let asks: [(&[&str], &str, Value); 4] = [
        (
            &["context", "front/src/pay.ts:settle"],
            "skim_context",
            json!({"target": "front/src/pay.ts:settle"}),
        ),
        (
            &[
                "query",
                "path",
                "front/src/api.ts:start",
                "twin1/app/main.py:persist_twin1",
            ],
            "skim_trace",
            json!({"mode": "path", "target": "front/src/api.ts:start", "to": "twin1/app/main.py:persist_twin1"}),
        ),
        (
            &["slice", "front/src/api.ts:start", "--forward", "--effects"],
            "skim_slice",
            json!({"target": "front/src/api.ts:start", "mode": "forward", "effects": true}),
        ),
        (
            &[
                "query",
                "callers",
                "twin1/app/main.py:dup_twin1",
                "--depth",
                "3",
            ],
            "skim_trace",
            json!({"mode": "callers", "target": "twin1/app/main.py:dup_twin1", "depth": 3}),
        ),
    ];
    let mut middle_without_prefix = false;
    let mut some_callers = false;
    let mut kept_partial = [0usize; 2];
    for (args, tool, margs) in &asks {
        let (full, _) = cli_json(&root, args);
        let mfull = mcp.call(tool, margs.clone());
        assert_eq!(
            mfull["result"]["structuredContent"]["data"], full["data"],
            "{args:?}"
        );
        for budget in (50..=1400).step_by(25) {
            let b = budget.to_string();
            let mut with = args.to_vec();
            with.extend(["--budget", &b]);
            let (v, t) = cli_json(&root, &with);
            coherent(&format!("cli {args:?}"), budget, &full, &v, t);
            let mut ma = margs.clone();
            ma["budget"] = json!(budget);
            let a = mcp.call(tool, ma);
            let s = &a["result"]["structuredContent"];
            coherent(
                &format!("mcp {args:?}"),
                budget,
                &full,
                s,
                structured_tokens(&a),
            );
            for (i, v) in [&v, s].into_iter().enumerate() {
                if v["data"].is_null() {
                    continue;
                }
                kept_partial[i] += usize::from(v["omitted"].is_array());
                match args[0] {
                    // the effect in the middle of the body is kept before the lines above it, with its guard
                    "context" => {
                        let flow: Vec<u64> = v["data"]["flow"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|f| f["startLine"].as_u64().unwrap())
                            .collect();
                        if flow.contains(&(MIDDLE_EFFECT as u64)) && !flow.contains(&7) {
                            middle_without_prefix = true;
                        }
                        if !flow.is_empty() {
                            assert!(flow.contains(&(PAY_GUARD as u64)), "{budget}: {flow:?}");
                        }
                    }
                    // the path is one atomic group: all its steps and the tied route, or no data
                    "query" if args[1] == "path" => {
                        assert_eq!(v["data"]["path"], full["data"]["path"], "{budget}");
                        assert_eq!(v["data"]["links"], full["data"]["links"], "{budget}");
                        assert_eq!(
                            claim_map(v),
                            [("Path".to_string(), "partial".to_string())],
                            "{budget}"
                        );
                    }
                    // an entry kept is whole: its path and via; one with an effect comes before those without
                    "slice" => {
                        let entries = v["data"]["entries"].as_array().unwrap();
                        if let Some(first) = entries.first() {
                            assert!(
                                entries
                                    .iter()
                                    .any(|e| !e["effects"].as_array().unwrap().is_empty())
                                    || entries.len()
                                        == full["data"]["entries"].as_array().unwrap().len(),
                                "{budget}: entries without the effect: {first}"
                            );
                        }
                    }
                    // the caller over the tied route keeps its alsoMatches; the claim stays partial; the data holds the
                    // hits whose lines are kept, so with the lines the claim counts as left out it makes the whole
                    _ => {
                        let left = v["claims"][0]["omitted"].as_u64().unwrap_or(0) as usize;
                        some_callers |= left > 0 && !v["data"].as_array().unwrap().is_empty();
                        assert_eq!(
                            v["data"].as_array().unwrap().len() + left,
                            full["data"].as_array().unwrap().len(),
                            "{budget}: {v}"
                        );
                        for h in v["data"].as_array().unwrap() {
                            if h["target"] == "front/src/api.ts:send" {
                                assert_eq!(
                                    h["links"][0]["alsoMatches"],
                                    json!(["twin2 POST /dup"]),
                                    "{budget}"
                                );
                            }
                        }
                        assert_eq!(claim_map(v)[0].1, "partial", "{budget}");
                    }
                }
            }
        }
    }
    assert!(
        middle_without_prefix,
        "no budget kept the middle effect without the lines before it"
    );
    assert!(
        kept_partial.iter().all(|&n| n > 0),
        "no budget kept a part of the data: {kept_partial:?}"
    );
    assert!(some_callers, "no budget kept some callers with their data");
    mcp.finish();
}

#[test]
fn unbudgeted_reads_stay_whole_and_reuse_never_points_at_lines_a_budget_left_out() {
    let (root, lines) = guard_project("budget-reuse");
    let show = skim(&root, &["show", "src/refund.ts:1-73"]).stdout;
    assert_eq!(numbered(&show).len(), 73, "{show}");
    assert!(!show.contains("omitted"));
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let cut = Mcp::text(&mcp.call(
        "skim_context",
        json!({"target": "src/refund.ts:approve", "budget": 300}),
    ));
    assert!(cut.contains("lines omitted"), "{cut}");
    // the compacted answer was not remembered as sent: reuse gives the whole function, not a reference to it
    let again = mcp.call(
        "skim_context",
        json!({"target": "src/refund.ts:approve", "reuse": true}),
    );
    let whole = Mcp::text(&again);
    assert!(!whole.contains("unchanged since"), "{whole}");
    assert_eq!(numbered(&whole).len(), 66);
    assert_eq!(numbered(&whole)[31], (35, lines[34].clone()));
    // now sent whole, a second reuse refers to it
    let third = Mcp::text(&mcp.call(
        "skim_context",
        json!({"target": "src/refund.ts:approve", "reuse": true}),
    ));
    assert!(third.contains("unchanged since"), "{third}");
    mcp.finish();
}
