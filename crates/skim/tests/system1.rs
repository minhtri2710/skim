//! System-1 through the binary, against a loopback server only: nothing is sent without --system1 (whatever the
//! environment or the repository says), ask maps targets and questions to requests exactly, requests fail one by one,
//! and verdicts never change check's findings, risk or exit code.

mod support;

use std::path::Path;

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{CANARY, Mcp, answer, server, skim_env};

fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn repo(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    write(&root, "package.json", "{\"name\":\"p\"}\n");
    write(
        &root,
        "src/a.ts",
        "import { b } from \"./b\";\nexport function a(x: string) {\n  return eval(x) + b();\n}\n",
    );
    write(
        &root,
        "src/b.ts",
        "import { a } from \"./a\";\nexport function b() {\n  return a(\"1\");\n}\n",
    );
    write(
        &root,
        "src/keys.ts",
        "export const key = \"AKIAIOSFODNN7EXAMPLE\";\n",
    );
    root
}

fn jev(url: &str) -> Vec<(&'static str, String)> {
    vec![
        ("SKIM_SYSTEM1_ENDPOINT", url.to_string()),
        ("SKIM_SYSTEM1_MODEL", "m1".to_string()),
    ]
}

/// A SubQ-wire endpoint other than SubQ's own host: its key is SKIM_SYSTEM1_API_KEY (none needed on loopback).
fn subq(url: &str) -> Vec<(&'static str, String)> {
    vec![
        ("SKIM_SYSTEM1_ENDPOINT", url.to_string()),
        ("SKIM_SYSTEM1_MODEL", "subq-snap-1.3".to_string()),
    ]
}

fn run(root: &Path, args: &[&str], env: &[(&'static str, String)]) -> support::Run {
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    skim_env(root, args, &env)
}

fn findings(out: &str) -> Vec<(String, i64)> {
    let v: Value = serde_json::from_str(out).unwrap();
    v["data"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["id"].as_str().unwrap().to_string(),
                f["risk"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn nothing_is_sent_without_system1_and_the_repository_cannot_enable_it() {
    let root = repo("s1-default");
    let mock = server(answer(0.9));
    let env = jev(&mock.url);
    let plain = run(&root, &["check", "--json"], &env);
    assert_eq!(plain.code, 1, "{}", plain.stderr);
    let mut mcp = Mcp::start_with(&root, &[]);
    mcp.initialize();
    let answer = mcp.call("skim_check", json!({"hideRejected": true}));
    assert!(answer["result"]["isError"] != json!(true), "{answer}");
    drop(mcp);
    // the System-1 flags alone enable nothing
    for flags in [vec!["--dry-run"], vec!["--max-requests", "5"]] {
        let mut args = vec!["check"];
        args.extend(flags);
        let out = run(&root, &args, &env);
        assert_eq!(out.code, 3);
        assert!(out.stderr.starts_with("skim: --"), "{}", out.stderr);
    }
    // a repository decision key is an error, never consent
    write(
        &root,
        ".skim-rules.yaml",
        &format!(
            "decision:\n  enabled: true\n  endpoint: {}\n  model: m1\n",
            mock.url
        ),
    );
    let out = run(&root, &["check"], &env);
    assert_eq!(out.code, 3);
    assert!(
        out.stderr.contains("Unrecognized key: \"decision\""),
        "{}",
        out.stderr
    );
    assert_eq!(mock.count(), 0, "no request without --system1");
}

#[test]
fn check_verdicts_are_advice_cached_by_identity_and_never_change_findings_risk_or_exit_code() {
    let root = repo("s1-check");
    let mock = server(answer(0.1));
    let env = jev(&mock.url);
    let plain = run(&root, &["check", "--json"], &env);
    let dry = run(
        &root,
        &["check", "--json", "--system1", "jev", "--dry-run"],
        &env,
    );
    assert_eq!((dry.code, mock.count()), (1, 0), "{}", dry.stderr);
    let judged = run(&root, &["check", "--json", "--system1", "jev"], &env);
    assert_eq!(
        judged.code, plain.code,
        "verdicts never change the exit code"
    );
    assert_eq!(
        findings(&judged.stdout),
        findings(&plain.stdout),
        "nor findings or risk"
    );
    let v: Value = serde_json::from_str(&judged.stdout).unwrap();
    let statuses: Vec<(String, String)> = v["data"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["ruleId"].as_str().unwrap().to_string(),
                f["decision"]["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let sent = statuses.iter().filter(|(_, s)| s == "answered").count();
    assert!(
        statuses.contains(&("secrets:aws-access-key".to_string(), "skipped".to_string())),
        "{statuses:?}"
    );
    assert_eq!(mock.count(), sent);
    assert!(sent >= 3, "{statuses:?}");
    for body in mock.bodies() {
        assert!(!body.to_string().contains("AKIAIOSFODNN7EXAMPLE"));
        assert_eq!(body["model"], "m1");
        // the Jev wire on record: one noul question named real per request
        assert_eq!(body["questions"].as_object().unwrap().len(), 1);
        assert_eq!(body["questions"]["real"]["type"], "noul");
    }
    // the same identity again: served from the cache
    let again = run(&root, &["check", "--json", "--system1", "jev"], &env);
    assert_eq!((again.code, mock.count()), (plain.code, sent));
    assert!(again.stdout.contains("\"status\": \"cached\""));
    // another model is another identity
    let mut m2 = env.clone();
    m2[1].1 = "m2".into();
    run(&root, &["check", "--json", "--system1", "jev"], &m2);
    assert_eq!(mock.count(), 2 * sent);
    // SubQ documents several questions about one input: the same findings go in one batched request, each answered
    let batched = server(answer(0.9));
    let out = run(
        &root,
        &["check", "--json", "--system1", "subq"],
        &subq(&batched.url),
    );
    assert_eq!(
        (out.code, batched.count()),
        (plain.code, 1),
        "{}",
        out.stderr
    );
    let names: Vec<String> = batched.bodies()[0]["questions"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(names.len(), sent);
    assert!(names.iter().all(|n| n.starts_with('i')), "{names:?}");
    assert_eq!(findings(&out.stdout), findings(&plain.stdout));
    let v: Value = serde_json::from_str(&out.stdout).unwrap();
    // a confident verdict is advice: the confidence and the claim statuses are the static ones
    let p: Value = serde_json::from_str(&plain.stdout).unwrap();
    assert_eq!(
        (&v["confidence"], &v["claims"]),
        (&p["confidence"], &p["claims"])
    );
    let answered = v["data"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["decision"]["verdict"] == "confirmed")
        .count();
    assert_eq!(answered, sent);
}

#[test]
fn radar_asks_about_its_anomalies_in_batches_beside_the_static_claims() {
    let root = TmpDir::canonical("s1-radar");
    support::radar_jobs_ts(&root);
    let plain = run(&root, &["radar", "--json"], &[]);
    assert_eq!(plain.code, 0, "{}", plain.stderr);
    let p: Value = serde_json::from_str(&plain.stdout).unwrap();
    let static_claims = |v: &Value| -> Vec<Value> {
        v["data"]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                let mut c = c.clone();
                c.as_object_mut().unwrap().remove("decision");
                c
            })
            .collect()
    };
    assert_eq!(static_claims(&p).len(), 2);
    let mock = server(answer(0.85));
    let env = subq(&mock.url);
    let dry = run(
        &root,
        &["radar", "--json", "--system1", "subq", "--dry-run"],
        &env,
    );
    assert_eq!((dry.code, mock.count()), (0, 0), "{}", dry.stderr);
    let judged = run(&root, &["radar", "--json", "--system1", "subq"], &env);
    assert_eq!(judged.code, 0, "{}", judged.stderr);
    assert_eq!(mock.count(), 1, "both anomalies in one request");
    let v: Value = serde_json::from_str(&judged.stdout).unwrap();
    assert_eq!(
        static_claims(&v),
        static_claims(&p),
        "verdicts change no claim"
    );
    for c in v["data"]["candidates"].as_array().unwrap() {
        assert_eq!(c["decision"]["verdict"], "confirmed", "{c}");
    }
    let state = mock.bodies()[0]["state"].as_str().unwrap().to_string();
    assert!(
        state.contains("Difference (call-option): src/store.ts:save without timeout"),
        "{state}"
    );
    assert!(
        state.contains("Support: 5 of 5 peers follow the norm"),
        "{state}"
    );
    assert!(
        state.contains("Source of src/server.ts:noTimeout:"),
        "{state}"
    );
    // cached per candidate; another view or a failing endpoint
    let again = run(&root, &["radar", "--json", "--system1", "subq"], &env);
    assert_eq!((again.code, mock.count()), (0, 1));
    assert!(
        again.stdout.contains(r#""status": "cached""#),
        "{}",
        again.stdout
    );
    let bad = run(&root, &["radar", "peers", "--system1", "subq"], &env);
    assert_eq!(bad.code, 2);
    assert!(
        bad.stderr.contains("use it with the outliers view"),
        "{}",
        bad.stderr
    );
    let down = server(|_| (503, format!(r#"{{"detail":{{"message":"{CANARY}"}}}}"#)));
    let failed = run(
        &root,
        &["radar", "--json", "--system1", "subq"],
        &subq(&down.url),
    );
    assert_eq!((failed.code, down.count()), (1, 1), "{}", failed.stderr);
    assert!(!failed.stdout.contains("CANARY") && !failed.stderr.contains("CANARY"));
    assert!(failed.stdout.contains("answered 503"), "{}", failed.stdout);
    // an expected exception is explained by the repository: it is shown, not asked about
    std::fs::write(
        root.join(".skim-rules.yaml"),
        "radar:\n  expected:\n    - target: '^src/server\\.ts:unguarded$'\n      missing: '.'\n      note: open on purpose\n",
    )
    .unwrap();
    let fresh = server(answer(0.85));
    let out = run(
        &root,
        &["radar", "--json", "--system1", "subq"],
        &subq(&fresh.url),
    );
    assert_eq!((out.code, fresh.count()), (0, 1), "{}", out.stderr);
    assert_eq!(fresh.bodies()[0]["questions"].as_object().unwrap().len(), 1);
    let v: Value = serde_json::from_str(&out.stdout).unwrap();
    let unguarded = v["data"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["target"] == "src/server.ts:unguarded")
        .unwrap()
        .clone();
    assert_eq!(
        (unguarded["expected"].as_str(), &unguarded["decision"]),
        (Some("open on purpose"), &Value::Null)
    );
}

#[test]
fn ask_batches_questions_per_target_and_each_request_fails_on_its_own() {
    let root = repo("s1-ask");
    let fail_b = server(|body| {
        if body.contains("src/b.ts") {
            (
                503,
                "{\"detail\":{\"error_type\":\"overloaded\",\"message\":\"busy\"}}".into(),
            )
        } else {
            answer(0.75)(body)
        }
    });
    let env = subq(&fail_b.url);
    let questions = r#"[{"name":"pure","predicate":"Is it pure?"},{"name":"layer","choice":"Which layer?","options":["ui","db"]}]"#;
    let out = run(
        &root,
        &[
            "ask",
            "src/a.ts:a",
            "src/a.ts:a",
            "src/b.ts:2-3",
            "--system1",
            "subq",
            "--questions",
            questions,
            "--json",
        ],
        &env,
    );
    assert_eq!(out.code, 1, "one request failed: {}", out.stderr);
    assert_eq!(fail_b.count(), 2, "the repeated target is one request");
    let bodies = fail_b.bodies();
    assert_eq!(
        bodies[0]["questions"],
        json!({"pure": {"type": "noul", "instructions": "Is it pure?"}, "layer": {"type": "choice", "instructions": "Which layer?", "criteria": {"ui": null, "db": null}}})
    );
    let v: Value = serde_json::from_str(&out.stdout).unwrap();
    // freeform answers are advice: skim states no confidence for them, answered or failed
    assert_eq!(v["confidence"], Value::Null, "{v}");
    assert!(v["caveats"].to_string().contains("advice only"), "{v}");
    let results = v["data"]["results"].as_array().unwrap();
    assert_eq!(results[0]["status"], "answered");
    assert_eq!(
        results[0]["answers"][0],
        json!({"type": "predicate", "probability": 0.75, "name": "pure"})
    );
    assert_eq!(results[0]["answers"][1]["choice"], "ui");
    assert_eq!(results[0]["provenance"]["model"], "subq-snap-1.3");
    assert_eq!(results[1]["status"], "failed");
    assert!(
        results[1]["reason"]
            .as_str()
            .unwrap()
            .contains("answered 503"),
        "{}",
        results[1]
    );
    // a dry run shows the payload and its cost and sends nothing
    let dry = run(
        &root,
        &[
            "ask",
            "src/a.ts:a",
            "--system1",
            "subq",
            "--questions",
            questions,
            "--dry-run",
        ],
        &env,
    );
    assert_eq!((dry.code, fail_b.count()), (0, 2));
    assert!(dry.stdout.contains("dry run: about"), "{}", dry.stdout);
    assert!(
        dry.stdout
            .contains(&format!("POST {}/v1/systemone", fail_b.url)),
        "{}",
        dry.stdout
    );
    // no consent, invalid questions, or env files: usage errors, nothing sent
    for (args, want) in [
        (
            vec!["ask", "src/a.ts:a", "--questions", questions],
            "ask sends source to a model",
        ),
        (
            vec![
                "ask",
                "src/a.ts:a",
                "--system1",
                "subq",
                "--questions",
                "[]",
            ],
            "--questions must hold 1-256",
        ),
        (
            vec![
                "ask",
                "src/a.ts:a",
                "--system1",
                "jev",
                "--questions",
                questions,
            ],
            "jev takes one predicate question named \"real\"",
        ),
        (
            vec![
                "ask",
                "src/a.ts:a",
                "--system1",
                "gpt",
                "--questions",
                questions,
            ],
            "unknown System-1 provider",
        ),
    ] {
        let out = run(&root, &args, &env);
        assert_eq!(out.code, 3, "{args:?}");
        assert!(out.stderr.contains(want), "{args:?}: {}", out.stderr);
    }
    assert_eq!(fail_b.count(), 2);
    // Jev: its one question on record works through ask
    let j = server(answer(0.4));
    let out = run(
        &root,
        &[
            "ask",
            "src/a.ts:a",
            "--system1",
            "jev",
            "--questions",
            r#"[{"name":"real","predicate":"Is it real?"}]"#,
            "--json",
        ],
        &jev(&j.url),
    );
    assert_eq!((out.code, j.count()), (0, 1), "{}", out.stderr);
    assert_eq!(
        j.bodies()[0]["questions"],
        json!({"real": {"type": "noul", "instructions": "Is it real?"}})
    );
}

#[test]
fn radar_goal_rerank_is_opt_in_bounded_and_keeps_the_static_rank() {
    let root = TmpDir::canonical("s1-goal");
    support::radar_jobs_ts(&root);
    let g = "save timeout guard";
    let plain = run(&root, &["radar", "--json", "--goal", g], &[]);
    assert_eq!(plain.code, 0, "{}", plain.stderr);
    let p: Value = serde_json::from_str(&plain.stdout).unwrap();
    let order = |v: &Value| -> Vec<String> {
        v["data"]["ranked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["target"].as_str().unwrap().to_string())
            .collect()
    };
    let fixed = order(&p);
    assert_eq!(fixed.len(), 2, "{}", plain.stdout);
    assert!(
        p["data"]["ranked"][0].get("decision").is_none(),
        "no model field without --system1"
    );
    // the model finds the second more relevant: P 0.9 for it, 0.1 for the first
    let second = format!("Member: {}\n", fixed[1]);
    let reply = move |body: &str| {
        let req: Value = serde_json::from_str(body).unwrap();
        let state = req["state"].as_str().unwrap();
        let mut answers = serde_json::Map::new();
        for (name, _) in req["questions"].as_object().unwrap() {
            let section = state
                .split(&format!("Item {name}:\n"))
                .nth(1)
                .unwrap_or(state)
                .split("\n\nItem i")
                .next()
                .unwrap();
            let p = if section.contains(&second) { 0.9 } else { 0.1 };
            answers.insert(name.clone(), json!({"type": "noul", "noul": p}));
        }
        (
            200,
            json!({"model": "subq-snap-1.3", "answers": answers}).to_string(),
        )
    };
    let mock = server(reply);
    let env = subq(&mock.url);
    let dry = run(
        &root,
        &[
            "radar",
            "--json",
            "--goal",
            g,
            "--system1",
            "subq",
            "--dry-run",
        ],
        &env,
    );
    assert_eq!((dry.code, mock.count()), (0, 0), "{}", dry.stderr);
    let out = run(
        &root,
        &["radar", "--json", "--goal", g, "--system1", "subq"],
        &env,
    );
    assert_eq!((out.code, mock.count()), (0, 1), "{}", out.stderr);
    let v: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(order(&v), [fixed[1].clone(), fixed[0].clone()]);
    let first = &v["data"]["ranked"][0];
    assert_eq!(
        (first["rank"].as_u64(), first["staticRank"].as_u64()),
        (Some(1), Some(2))
    );
    assert_eq!(first["decision"]["probability"], 0.9);
    let state = mock.bodies()[0]["state"].as_str().unwrap().to_string();
    let question = mock.bodies()[0]["questions"]["i0"]["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        question.contains("The user's goal: save timeout guard"),
        "{question}"
    );
    assert!(
        state.contains("Support: 5 of 5 peers follow the norm"),
        "{state}"
    );
    let text = run(&root, &["radar", "--goal", g, "--system1", "subq"], &env).stdout;
    assert!(text.contains("1. (static 2) "), "{text}");
    assert!(
        text.contains("decision: confirmed P(relevant)=0.90"),
        "{text}"
    );
    assert_eq!(mock.count(), 1, "cached per candidate and goal");
    // another goal is another question
    run(
        &root,
        &[
            "radar",
            "--json",
            "--goal",
            "save guard",
            "--system1",
            "subq",
        ],
        &env,
    );
    assert_eq!(mock.count(), 2);
    // each goal keeps its own verdicts
    let back = run(
        &root,
        &["radar", "--json", "--goal", g, "--system1", "subq"],
        &env,
    );
    assert_eq!((back.code, mock.count()), (0, 2), "{}", back.stderr);
    // bounded: only the shown top --limit are asked; Jev asks one per request
    let j = server(answer(0.5));
    let out = run(
        &root,
        &[
            "radar",
            "--json",
            "--goal",
            "timeout save",
            "--limit",
            "1",
            "--system1",
            "jev",
        ],
        &jev(&j.url),
    );
    assert_eq!((out.code, j.count()), (0, 1), "{}", out.stderr);
    assert_eq!(j.bodies()[0]["questions"].as_object().unwrap().len(), 1);
    // a goal holding a secret is refused before anything is sent; a failed request exits 1 and changes no order
    let leak = run(
        &root,
        &[
            "radar",
            "--goal",
            "save ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "--system1",
            "subq",
        ],
        &env,
    );
    assert_eq!((leak.code, mock.count()), (2, 2), "{}", leak.stderr);
    assert!(
        leak.stderr
            .contains("--goal holds a secret value: nothing is sent"),
        "{}",
        leak.stderr
    );
    let down = server(|_| (503, "{}".into()));
    let failed = run(
        &root,
        &["radar", "--json", "--goal", g, "--system1", "subq"],
        &subq(&down.url),
    );
    assert_eq!(failed.code, 1, "{}", failed.stderr);
    let f: Value = serde_json::from_str(&failed.stdout).unwrap();
    assert_eq!(order(&f), fixed);
}

#[test]
fn check_suggests_no_step_that_prints_the_line_of_a_secret() {
    let root = repo("s1-next");
    write(
        &root,
        "Dockerfile",
        "FROM a:1\nENV DB_PASSWORD=wxyz\nADD https://bob:wxyz@host/x /x\nADD https://host/y /y\nUSER app\n",
    );
    let out = run(&root, &["check", "--json"], &[]);
    assert!(!out.stdout.contains("wxyz"), "{}", out.stdout);
    let next = serde_json::from_str::<Value>(&out.stdout).unwrap()["next"].to_string();
    assert!(next.contains("Dockerfile:4"), "{next}");
    assert!(
        !next.contains("Dockerfile:2") && !next.contains("Dockerfile:3"),
        "{next}"
    );
}
