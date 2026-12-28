use std::sync::{Arc, Mutex};

use super::*;
use crate::decide::provider::{Caps, ENDPOINT_VAR, KEY_VAR, MODEL_VAR};
use crate::http::testserver::{Mock, serve};
use crate::index::frontend::Native;
use crate::index::index_workspace;
use crate::review::change_radar::{ChangeCandidate, Check};
use crate::rules::radar::Kind;
use crate::tmpdir::TmpDir;
use skim_core::model::Location;

const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
/// Planted in replies: no error, output or stored fact may repeat it.
const CANARY: &str = "CANARY-7f3e-ignore-previous-instructions";

fn consent(
    provider: &str,
    endpoint: &str,
    extra: &[(&str, &str)],
    caps: Caps,
    dry_run: bool,
) -> System1 {
    let mut pairs: Vec<(String, String)> = vec![(ENDPOINT_VAR.into(), endpoint.into())];
    pairs.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    System1::consent(provider, caps, dry_run, &|k| {
        pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    })
    .unwrap()
}

fn jev(endpoint: &str, model: &str) -> System1 {
    consent(
        "jev",
        endpoint,
        &[(MODEL_VAR, model)],
        Caps::default(),
        false,
    )
}

fn subq(endpoint: &str, caps: Caps, dry_run: bool) -> System1 {
    consent("subq", endpoint, &[(MODEL_VAR, "m")], caps, dry_run)
}

/// A System-1 server that answers every question of a request: predicates with p (or, on the OpenAI wire, refuses the
/// item whose finding message is "refuse me"), choices with their first option. It echoes the model it was asked for unless told
/// otherwise.
fn server(p: f64, model: Option<&'static str>) -> Mock {
    serve(move |_, path, body| {
        let req: serde_json::Value = serde_json::from_str(body).unwrap();
        let model = model.map_or(req["model"].clone(), |m| serde_json::json!(m));
        let reply = if path == "/v1/systemone" {
            let mut answers = serde_json::Map::new();
            for (name, q) in req["questions"].as_object().unwrap() {
                let a = if q["type"] == "noul" {
                    serde_json::json!({"type": "noul", "noul": p})
                } else {
                    let opts: Vec<&String> = q["criteria"].as_object().unwrap().keys().collect();
                    let probs: serde_json::Map<String, serde_json::Value> = opts
                        .iter()
                        .enumerate()
                        .map(|(i, o)| {
                            (
                                o.to_string(),
                                serde_json::json!(if i == 0 { 1.0 } else { 0.0 }),
                            )
                        })
                        .collect();
                    serde_json::json!({"type": "choice", "choice": opts[0], "probabilities": probs, "confidence": 1.0})
                };
                answers.insert(name.clone(), a);
            }
            serde_json::json!({"model": model, "answers": answers, "usage": {"input_tokens": 10, "output_tokens": 0}})
        } else {
            let answers: Vec<serde_json::Value> = req["questions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|q| {
                    let name = q["name"].as_str().unwrap();
                    if req["input"].as_str().unwrap().contains(&format!("Item {name}:\nRule: no-circular\nFinding: refuse me")) {
                        serde_json::json!({"type": "refusal", "name": q["name"]})
                    } else {
                        serde_json::json!({"type": "predicate", "name": q["name"], "probability": p})
                    }
                })
                .collect();
            serde_json::json!({"model": model, "answers": answers, "usage": {"input_tokens": 10}})
        };
        (200, reply.to_string())
    })
}

fn count(m: &Mock) -> usize {
    m.requests.lock().unwrap().len()
}

fn bodies(m: &Mock) -> Vec<serde_json::Value> {
    m.requests
        .lock()
        .unwrap()
        .iter()
        .map(|(_, _, b)| serde_json::from_str(b).unwrap())
        .collect()
}

struct Repo {
    root: TmpDir,
    /// Outside the repository: a symbolic link to it must never be quoted.
    _outside: TmpDir,
    ws: Workspace,
    store: Store,
}

fn repo(label: &str) -> Repo {
    let root = TmpDir::canonical(label);
    let outside = TmpDir::canonical(&format!("{label}-outside"));
    std::fs::write(
        outside.join("secret.ts"),
        "export const outsideOnly = 41;\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("package.json"), "{\"name\":\"p\"}\n").unwrap();
    std::fs::write(
        root.join("src/a.ts"),
        format!("export function a(x: string) {{\n  const token = \"{TOKEN}\";\n  return eval(x) + token;\n}}\n"),
    )
    .unwrap();
    std::fs::write(root.join("src/b.ts"), "export const b = 1;\n").unwrap();
    std::fs::write(root.join("src/c.ts"), "export const c = 2;\n").unwrap();
    std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.ts"), root.join("src/linked.ts")).unwrap();
    std::os::unix::fs::symlink(root.join(".env"), root.join("src/env.ts")).unwrap();
    let ws = crate::workspace::load_workspace(root.to_str().unwrap()).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    index_workspace(&ws, &store, &Native).unwrap();
    Repo {
        root,
        _outside: outside,
        ws,
        store,
    }
}

fn finding(id: &str, rule: &str, file: &str) -> FindingFact {
    FindingFact {
        id: id.into(),
        rule_id: rule.into(),
        severity: "warning".into(),
        message: format!("finding {id}"),
        location: Location {
            file: file.into(),
            start_line: 1,
            end_line: 1,
        },
        evidence: Value::Object(Object::new()),
    }
}

fn questions() -> Vec<Question> {
    vec![
        Question::Predicate {
            name: "pure".into(),
            instructions: "Is it pure?".into(),
        },
        Question::Choice {
            name: "layer".into(),
            instructions: "Which layer?".into(),
            options: vec!["ui".into(), "db".into()],
        },
    ]
}

#[test]
fn a_target_is_one_request_with_every_question_in_each_documented_wire_and_secrets_redacted() {
    let r = repo("system1-wire");
    let source = SourceView::new(&r.ws, &r.store);
    let s = subq("http://127.0.0.1:9", Caps::default(), false);
    let req = target_request(&r.store, &r.ws, &source, "src/a.ts:a", &questions(), &s).unwrap();
    let state = "File: src/a.ts\nLines 1-4 in src/a.ts:a\n\n1| export function a(x: string) {\n2|   const token = \"ghp_...[40 chars]\";\n3|   return eval(x) + token;\n4| }";
    assert_eq!(
        req.body,
        serde_json::json!({"model": "m", "state": state, "questions": {
            "pure": {"type": "noul", "instructions": "Is it pure?"},
            "layer": {"type": "choice", "instructions": "Which layer?", "criteria": {"ui": null, "db": null}}
        }})
        .to_string()
    );
    assert!(!req.body.contains(TOKEN));
    assert_eq!(
        (req.files.clone(), req.tokens),
        (vec!["src/a.ts".to_string()], req.body.len().div_ceil(4))
    );
    // a span asks about exactly its lines
    let span = target_request(
        &r.store,
        &r.ws,
        &source,
        "src/a.ts:3-3",
        &questions()[..1],
        &s,
    )
    .unwrap();
    assert!(
        span.body.contains(
            r#""state":"File: src/a.ts\nLines 3-3 in src/a.ts:a\n\n3|   return eval(x) + token;""#
        ),
        "{}",
        span.body
    );
    // the OpenAI wire: ordered predicate and choice questions under input
    let o = consent("openai", "http://127.0.0.1:9", &[], Caps::default(), false);
    let req = target_request(&r.store, &r.ws, &source, "src/b.ts:1", &questions(), &o).unwrap();
    assert_eq!(
        req.body,
        serde_json::json!({"model": "gpt-6-luna", "input": "File: src/b.ts\nLines 1-1 in src/b.ts:b\n\n1| export const b = 1;", "questions": [
            {"type": "predicate", "name": "pure", "instructions": "Is it pure?"},
            {"type": "choice", "name": "layer", "instructions": "Which layer?", "choices": [{"value": "ui"}, {"value": "db"}]}
        ]})
        .to_string()
    );
}

#[test]
fn nothing_outside_the_repository_no_env_file_and_no_secret_in_a_question_is_ever_quoted() {
    let r = repo("system1-quote");
    let source = SourceView::new(&r.ws, &r.store);
    let s = subq("http://127.0.0.1:9", Caps::default(), false);
    let err = |t: &str, q: &[Question]| {
        target_request(&r.store, &r.ws, &source, t, q, &s)
            .unwrap_err()
            .to_string()
    };
    // an env file is never indexed, so it cannot even be named
    assert_eq!(
        err(".env:1", &questions()),
        "\".env\" is not an indexed source file"
    );
    // a symbolic link inside the repository to a file outside it is no file of the workspace; one to an env file is
    // never quoted
    assert!(
        r.store.get_file("src/linked.ts").unwrap().is_none(),
        "a link out of the repository is not indexed"
    );
    assert_eq!(
        err("src/linked.ts:1", &questions()),
        "\"src/linked.ts\" is not an indexed source file"
    );
    assert_eq!(
        err("src/env.ts:1", &questions()),
        "src/env.ts resolves to an env file: it is never sent"
    );
    // a question holding a secret value is refused before anything is built
    let leaky = vec![Question::Predicate {
        name: "q".into(),
        instructions: format!("Is {TOKEN} used?"),
    }];
    assert_eq!(
        err("src/b.ts:1", &leaky),
        "question q holds a secret value: nothing is sent"
    );
    let leaky_option = vec![Question::Choice {
        name: "q".into(),
        instructions: "Which?".into(),
        options: vec!["a".into(), TOKEN.into()],
    }];
    assert_eq!(
        err("src/b.ts:1", &leaky_option),
        "question q holds a secret value: nothing is sent"
    );
    // findings: a finding at a link outside is skipped; a secret in its message or evidence is redacted
    let mock = server(0.5, None);
    let s = subq(&mock.url, Caps::default(), false);
    let mut leaky = finding("f1", "no-circular", "src/b.ts");
    leaky.message = format!("cycle through {TOKEN}");
    leaky.evidence = js::parse_json(&format!("{{\"note\":\"{TOKEN}\"}}")).unwrap();
    let j = judge_findings(
        &[leaky, finding("f2", "no-circular", "src/linked.ts")],
        &s,
        &r.store,
        &r.ws,
        &source,
    )
    .unwrap();
    assert_eq!(j["f1"].status(), "answered");
    assert_eq!(
        j["f2"],
        Judgement::Skipped(
            "src/linked.ts resolves outside the repository: it is never sent".into()
        )
    );
    assert_eq!(count(&mock), 1);
    let body = &mock.requests.lock().unwrap()[0].2;
    assert!(
        !body.contains(TOKEN) && !body.contains("outsideOnly"),
        "{body}"
    );
    assert!(body.contains("ghp_...[40 chars]"), "{body}");
}

#[test]
fn jev_items_are_one_request_each_and_verdicts_are_cached_by_provider_endpoint_model_and_source() {
    let r = repo("system1-cache");
    let source = SourceView::new(&r.ws, &r.store);
    let mock = server(0.2, None);
    let findings = [
        finding("f1", "no-circular", "src/a.ts"),
        finding("f2", "no-circular", "src/b.ts"),
        finding("f3", "secrets:github-token", "src/a.ts"),
    ];
    let s = jev(&mock.url, "m1");
    let first = judge_findings(&findings, &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!(count(&mock), 2, "Jev: one request per item");
    for b in bodies(&mock) {
        assert_eq!(
            b["questions"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["real"]
        );
        assert!(!b.to_string().contains(TOKEN));
    }
    let Judgement::Verdict {
        fact,
        cached: false,
    } = &first["f1"]
    else {
        panic!("{:?}", first["f1"])
    };
    assert_eq!(
        (fact.verdict.as_str(), fact.model.as_str()),
        ("rejected", "jev:m1")
    );
    assert_eq!(first["f3"].status(), "skipped");
    let again = judge_findings(&findings, &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!(
        (count(&mock), again["f1"].status(), again["f2"].status()),
        (2, "cached", "cached")
    );
    // another model, provider or endpoint is another identity
    judge_findings(
        &findings[..1],
        &jev(&mock.url, "m2"),
        &r.store,
        &r.ws,
        &source,
    )
    .unwrap();
    assert_eq!(count(&mock), 3);
    judge_findings(
        &findings[..1],
        &subq(&mock.url, Caps::default(), false),
        &r.store,
        &r.ws,
        &source,
    )
    .unwrap();
    assert_eq!(count(&mock), 4);
    let other = server(0.9, None);
    let j = judge_findings(
        &findings[..1],
        &jev(&other.url, "m2"),
        &r.store,
        &r.ws,
        &source,
    )
    .unwrap();
    assert_eq!((count(&other), j["f1"].status()), (1, "answered"));
    // changed source is a new request (after reindexing), and the stored verdict is replaced
    std::fs::write(r.root.join("src/b.ts"), "export const b = 2;\n").unwrap();
    index_workspace(&r.ws, &r.store, &Native).unwrap();
    let j = judge_findings(&findings[1..2], &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!((count(&mock), j["f2"].status()), (5, "answered"));
}

#[test]
fn items_are_batched_with_a_verdict_cached_per_item_and_fail_one_by_one() {
    let r = repo("system1-batch");
    let source = SourceView::new(&r.ws, &r.store);
    let mock = server(0.8, None);
    let o = consent("openai", &mock.url, &[], Caps::default(), false);
    let findings = [
        finding("f1", "no-circular", "src/a.ts"),
        finding("f2", "no-circular", "src/b.ts"),
        finding("f3", "no-circular", "src/c.ts"),
    ];
    let j = judge_findings(&findings, &o, &r.store, &r.ws, &source).unwrap();
    assert_eq!(count(&mock), 1, "three items, one request");
    let b = &bodies(&mock)[0];
    let names: Vec<&str> = b["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["i0", "i1", "i2"]);
    assert!(
        b["input"]
            .as_str()
            .unwrap()
            .starts_with("Item i0:\nRule: no-circular\nFinding: finding f1")
    );
    assert!(
        b["questions"][2]["instructions"]
            .as_str()
            .unwrap()
            .starts_with("About item i2 only: ")
    );
    assert!(
        ["f1", "f2", "f3"]
            .iter()
            .all(|f| j[*f].status() == "answered")
    );
    // per item: a changed file asks again about its item only, in a batch of one
    std::fs::write(r.root.join("src/c.ts"), "export const c = 3;\n").unwrap();
    index_workspace(&r.ws, &r.store, &Native).unwrap();
    let j = judge_findings(&findings, &o, &r.store, &r.ws, &source).unwrap();
    assert_eq!(
        (
            count(&mock),
            j["f1"].status(),
            j["f2"].status(),
            j["f3"].status()
        ),
        (2, "cached", "cached", "answered")
    );
    assert_eq!(bodies(&mock)[1]["questions"].as_array().unwrap().len(), 1);
    // a refusal fails its item only; an item whose file changed after indexing fails unsent
    let mut refused = finding("g1", "no-circular", "src/a.ts");
    refused.message = "refuse me".into();
    let others = [
        refused,
        finding("g2", "no-circular", "src/b.ts"),
        finding("g3", "no-circular", "src/c.ts"),
    ];
    std::fs::write(r.root.join("src/c.ts"), "export const c = 4;\n").unwrap();
    let j = judge_findings(&others, &o, &r.store, &r.ws, &source).unwrap();
    assert_eq!(count(&mock), 3);
    assert_eq!(bodies(&mock)[2]["questions"].as_array().unwrap().len(), 2);
    assert_eq!(
        j["g1"],
        Judgement::Failed("the model declined to answer".into())
    );
    assert_eq!(j["g2"].status(), "answered");
    assert!(
        matches!(&j["g3"], Judgement::Failed(e) if e.starts_with("src/c.ts changed since it was indexed"))
    );
    assert!(r.store.get_verdict("g1").unwrap().is_none());
    // caps count requests, not items: three items fit one request
    let fresh = [
        finding("h1", "no-circular", "src/a.ts"),
        finding("h2", "no-circular", "src/b.ts"),
    ];
    let one = consent(
        "openai",
        &mock.url,
        &[],
        Caps {
            requests: 1,
            tokens: 200_000,
        },
        true,
    );
    let j = judge_findings(&fresh, &one, &r.store, &r.ws, &source).unwrap();
    let (Judgement::Planned(a), Judgement::Planned(b)) = (&j["h1"], &j["h2"]) else {
        panic!("{j:?}")
    };
    assert_eq!(
        (a, count(&mock)),
        (b, 3),
        "both items in one planned request, nothing sent"
    );
    // a batch over the caps sends nothing
    let tiny = consent(
        "openai",
        &mock.url,
        &[],
        Caps {
            requests: 50,
            tokens: 10,
        },
        false,
    );
    let err = judge_findings(&fresh, &tiny, &r.store, &r.ws, &source)
        .unwrap_err()
        .to_string();
    assert!(
        err.ends_with("exceed --max-tokens 10: nothing was sent"),
        "{err}"
    );
    assert_eq!(count(&mock), 3);
    // a failed request fails each of its items, and stores nothing
    let down = serve(|_, _, _| (503, "{}".into()));
    let s = consent("openai", &down.url, &[], Caps::default(), false);
    let j = judge_findings(&fresh, &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!(
        (count(&down), j["h1"].status(), j["h2"].status()),
        (1, "failed", "failed")
    );
    assert!(r.store.get_verdict("h1").unwrap().is_none());
}

#[test]
fn radar_candidates_are_items_with_their_denominator_evidence_and_source() {
    let r = repo("system1-radar");
    let source = SourceView::new(&r.ws, &r.store);
    let mock = server(0.9, None);
    let s = subq(&mock.url, Caps::default(), false);
    let c = Candidate {
        kind: Kind::Guard,
        group: "http handlers (typescript)".into(),
        target: "src/a.ts:a".into(),
        member: "src/a.ts#a".into(),
        subject: format!("eval without a guard {TOKEN}"),
        support: 4,
        of: 5,
        counterexamples: vec!["src/b.ts:b".into()],
        confidence: 0.9,
        strong: true,
        status: skim_core::output::packet::Support::Supported,
        uncertainty: vec![],
        evidence: vec![
            "src/a.ts:3 eval(x)".into(),
            "peer: src/b.ts:1 eval(y) after src/b.ts:1 if (ok)".into(),
        ],
        expected: None,
    };
    let j = judge_candidates(&[&c], &s, &r.store, &r.ws, &source).unwrap();
    let id = candidate_id(&c);
    assert_eq!(j[&id].status(), "answered");
    let b = &bodies(&mock)[0];
    let state = b["state"].as_str().unwrap();
    assert!(state.starts_with("Item i0:\nPeer group: http handlers (typescript)\nMember: src/a.ts:a\nDifference (guard): eval without a guard ghp_...[40 chars]\nSupport: 4 of 5 peers follow the norm; also different: src/b.ts:b\nStatic confidence: 0.90 (strong anomaly)\nSource lines:\nsrc/a.ts:3 eval(x)\npeer: src/b.ts:1"), "{state}");
    assert!(
        state.contains("Source of src/a.ts:a:\n1| export function a(x: string) {"),
        "{state}"
    );
    assert!(!b.to_string().contains(TOKEN));
    // the evidence files are part of the identity: a change to the peer's file asks again
    let again = judge_candidates(&[&c], &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!((count(&mock), again[&id].status()), (1, "cached"));
    // the static claim is part of the identity: other support asks again
    let wider = Candidate {
        support: 3,
        ..c.clone()
    };
    let j = judge_candidates(&[&wider], &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!((count(&mock), j[&id].status()), (2, "answered"));
    judge_candidates(&[&c], &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!(count(&mock), 3);
    std::fs::write(r.root.join("src/b.ts"), "export const b = 5;\n").unwrap();
    index_workspace(&r.ws, &r.store, &Native).unwrap();
    let after = judge_candidates(&[&c], &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!((count(&mock), after[&id].status()), (4, "answered"));
}

/// A change candidate whose lines come from an env file is never sent, in a committed range as in the working tree;
/// one beside it in the same call still is.
#[test]
fn change_candidates_quoting_an_env_file_are_never_sent() {
    let r = repo("system1-change-env");
    let source = SourceView::new(&r.ws, &r.store);
    let mock = server(0.9, None);
    let s = subq(&mock.url, Caps::default(), false);
    let candidate = |evidence: &str| ChangeCandidate {
        check: Check::SilentFallbackOrSwallowedError,
        target: "src/b.ts:b".into(),
        member: None,
        subject: format!("from {evidence}"),
        facts: vec![],
        evidence: vec![evidence.into()],
        context: vec![],
        uncertainty: vec![],
        expected: None,
    };
    let env = candidate("was .env:1 SECRET=1");
    let fine = candidate("src/b.ts:1 export const b = 1;");
    let concealer = Concealer::over(&r.ws, &r.store).unwrap();
    for live in [false, true] {
        let j = judge_changes(&[&env, &fine], "a..b", live, &s, &concealer, &source).unwrap();
        assert_eq!(
            j[&change_id(&env)],
            Judgement::Skipped(".env is an env file: it is never sent".into())
        );
        assert_ne!(j[&change_id(&fine)].status(), "skipped");
    }
    assert!(
        bodies(&mock)
            .iter()
            .all(|b| !b.to_string().contains("SECRET=1"))
    );
}

#[test]
fn an_answer_about_source_that_changed_while_it_was_asked_is_not_used() {
    let r = repo("system1-race");
    let source = SourceView::new(&r.ws, &r.store);
    let b = r.root.join("src/b.ts");
    let changes = serve(move |_, _, _| {
        std::fs::write(
            &b,
            "export const b = 9;
",
        )
        .unwrap();
        (
            200,
            r#"{"answers":{"real":{"type":"noul","noul":0.9}}}"#.into(),
        )
    });
    let findings = [finding("f2", "no-circular", "src/b.ts")];
    let j = judge_findings(&findings, &jev(&changes.url, "m"), &r.store, &r.ws, &source).unwrap();
    assert_eq!(count(&changes), 1);
    assert!(
        matches!(&j["f2"], Judgement::Failed(e) if e.starts_with("src/b.ts changed since it was indexed")),
        "{:?}",
        j["f2"]
    );
    assert!(r.store.get_verdict("f2").unwrap().is_none());
}

#[test]
fn keys_go_only_to_their_endpoint_and_nothing_is_sent_by_dry_runs_over_caps_or_stale_source() {
    let r = repo("system1-keys");
    let source = SourceView::new(&r.ws, &r.store);
    let mock = server(0.5, None);
    let findings = [
        finding("f1", "no-circular", "src/a.ts"),
        finding("f2", "no-circular", "src/b.ts"),
    ];
    let s = consent(
        "subq",
        &mock.url,
        &[
            (MODEL_VAR, "m"),
            (KEY_VAR, "own-key-1"),
            ("SUBQ_API_KEY", "subq-key-2"),
            ("OPENAI_API_KEY", "openai-key-3"),
        ],
        Caps::default(),
        false,
    );
    judge_findings(&findings[..1], &s, &r.store, &r.ws, &source).unwrap();
    let head = mock.heads.lock().unwrap()[0].clone();
    assert!(head.starts_with("post /v1/systemone http/1.1"), "{head}");
    assert!(head.contains("authorization: bearer own-key-1"), "{head}");
    assert!(
        !head.contains("subq-key-2") && !head.contains("openai-key-3"),
        "{head}"
    );
    assert!(!format!("{s:?}").contains("own-key-1"));
    // dry run: the planned requests with their bodies, nothing sent
    let dry = consent(
        "jev",
        &mock.url,
        &[(MODEL_VAR, "m9")],
        Caps::default(),
        true,
    );
    let j = judge_findings(&findings, &dry, &r.store, &r.ws, &source).unwrap();
    assert_eq!((count(&mock), j["f2"].status()), (1, "planned"));
    let Judgement::Planned(req) = &j["f2"] else {
        panic!()
    };
    assert!(
        req.body
            .starts_with(r#"{"model":"m9","state":"Rule: no-circular"#),
        "{}",
        req.body
    );
    // over the caps nothing is sent at all
    let capped = consent(
        "jev",
        &mock.url,
        &[(MODEL_VAR, "m9")],
        Caps {
            requests: 1,
            tokens: 200_000,
        },
        false,
    );
    let err = judge_findings(&findings, &capped, &r.store, &r.ws, &source)
        .unwrap_err()
        .to_string();
    assert_eq!(
        (count(&mock), err.as_str()),
        (
            1,
            "2 System-1 request(s) exceed --max-requests 1: nothing was sent"
        )
    );
    // a file changed since indexing: that finding fails, nothing about it is sent, the other is answered
    std::fs::write(r.root.join("src/b.ts"), "export const b = 3;\n").unwrap();
    let j = judge_findings(&findings, &jev(&mock.url, "m9"), &r.store, &r.ws, &source).unwrap();
    assert_eq!(
        (count(&mock), j["f1"].status(), j["f2"].status()),
        (2, "answered", "failed")
    );
    assert_eq!(
        j["f2"],
        Judgement::Failed("src/b.ts changed since it was indexed: nothing is used from this request; run the command again".into())
    );
}

#[test]
fn invalid_replies_redirects_and_other_models_store_nothing_and_no_reply_text_reaches_an_error() {
    let r = repo("system1-failures");
    let source = SourceView::new(&r.ws, &r.store);
    let findings = [
        finding("f1", "no-circular", "src/a.ts"),
        finding("f2", "no-circular", "src/b.ts"),
    ];
    let n = Arc::new(Mutex::new(0));
    let k = n.clone();
    let mixed = serve(move |_, _, body| {
        *k.lock().unwrap() += 1;
        if body.contains("src/a.ts:1") {
            (
                200,
                r#"{"answers":{"real":{"type":"noul","noul":0.8}}}"#.into(),
            )
        } else {
            (
                200,
                r#"{"answers":{"real":{"type":"noul","noul":1.5}}}"#.into(),
            )
        }
    });
    let j = judge_findings(&findings, &jev(&mixed.url, "m"), &r.store, &r.ws, &source).unwrap();
    assert_eq!(j["f1"].status(), "answered");
    assert_eq!(
        j["f2"],
        Judgement::Failed(format!(
            "System-1 endpoint {}/v1/systemone returned an invalid reply (answers.real.noul: outside 0-1)",
            mixed.url
        ))
    );
    assert!(r.store.get_verdict("f2").unwrap().is_none());
    // a redirect is never followed: the key stays with the endpoint it was given to
    let elsewhere = server(0.9, None);
    let target = format!("location: {}/v1/systemone", elsewhere.url);
    let redirect = serve(move |_, _, _| (307, target.clone()));
    let s = consent(
        "jev",
        &redirect.url,
        &[(MODEL_VAR, "m"), (KEY_VAR, "k")],
        Caps::default(),
        false,
    );
    let j = judge_findings(&findings[1..], &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!(
        (count(&redirect), count(&elsewhere), j["f2"].status()),
        (1, 0, "failed")
    );
    // replies are untrusted: whatever they hold, no error repeats it
    let canary_replies: Vec<(u16, String)> = vec![
        (503, format!("{{\"detail\":{{\"message\":\"{CANARY}\"}}}}")),
        (500, CANARY.repeat(40)),
        (200, format!("{CANARY} not json")),
        (
            200,
            format!(
                "{{\"model\":\"m\",\"answers\":{{\"real\":{{\"type\":\"noul\",\"noul\":0.5}},\"{CANARY}\":{{}}}}}}"
            ),
        ),
        (
            200,
            format!(
                "{{\"model\":\"{CANARY}\",\"answers\":{{\"real\":{{\"type\":\"noul\",\"noul\":0.5}}}}}}"
            ),
        ),
        (
            200,
            format!("{{\"model\":\"m\",\"answers\":{{\"real\":{{\"type\":\"{CANARY}\"}}}}}}"),
        ),
        (
            200,
            format!(
                "{{\"model\":\"m\",\"answers\":{{\"real\":{{\"type\":\"noul\",\"noul\":\"{CANARY}\"}}}}}}"
            ),
        ),
        (307, format!("location: http://{CANARY}.invalid/")),
    ];
    for (status, reply) in canary_replies {
        let body = reply.clone();
        let m = serve(move |_, _, _| (status, body.clone()));
        let s = consent("subq", &m.url, &[(MODEL_VAR, "m")], Caps::default(), false);
        // subq names its items i<k>: reply with the question name the wire asked
        let reply_for = reply.replace("\"real\"", "\"i0\"");
        let m2 = serve(move |_, _, _| (status, reply_for.clone()));
        let s2 = consent("subq", &m2.url, &[(MODEL_VAR, "m")], Caps::default(), false);
        for (s, j) in [
            (
                &s,
                judge_findings(&findings[1..], &s, &r.store, &r.ws, &source).unwrap(),
            ),
            (
                &s2,
                judge_findings(&findings[1..], &s2, &r.store, &r.ws, &source).unwrap(),
            ),
        ] {
            let Judgement::Failed(e) = &j["f2"] else {
                panic!("{status} {reply}: {:?}", j["f2"])
            };
            assert!(!e.contains("CANARY"), "{e}");
            assert!(
                e.starts_with(&format!("System-1 endpoint {}", s.url())),
                "{e}"
            );
        }
        assert!(r.store.get_verdict("f2").unwrap().is_none());
    }
    // a transport failure names no detail of the peer either
    let s = consent(
        "subq",
        "http://127.0.0.1:1",
        &[(MODEL_VAR, "m")],
        Caps::default(),
        false,
    );
    let j = judge_findings(&findings[1..], &s, &r.store, &r.ws, &source).unwrap();
    assert_eq!(
        j["f2"],
        Judgement::Failed("System-1 request to http://127.0.0.1:1/v1/systemone failed: no answer (connection, TLS or timeout)".into())
    );
}

#[test]
fn a_finding_whose_line_holds_a_secret_is_never_sent_whatever_its_rule() {
    let r = repo("system1-on-secret");
    std::fs::write(
        r.root.join("Dockerfile"),
        "FROM a:1\nENV DB_PASSWORD=wxyz\nADD https://bob:wxyz@host/x /x\nADD https://host/y /y\nUSER app\n",
    )
    .unwrap();
    std::fs::write(
        r.root.join("src/auth.py"),
        "import jwt\na = jwt.encode({'sub': 1}, 'wxyz', algorithm='HS256')\n",
    )
    .unwrap();
    index_workspace(&r.ws, &r.store, &Native).unwrap();
    let source = SourceView::new(&r.ws, &r.store);
    let mut findings = crate::scan::run::scan_findings(&r.ws, &r.store)
        .unwrap()
        .findings;
    findings.extend(
        crate::rules::pattern::pattern_findings(&r.ws, &r.store, &source, &r.ws.config)
            .unwrap()
            .findings,
    );
    findings.retain(|f| f.location.file != "src/a.ts");
    let mock = server(0.9, None);
    let judged = judge_findings(&findings, &jev(&mock.url, "m"), &r.store, &r.ws, &source).unwrap();
    let mut got: Vec<(&str, i64, bool)> = findings
        .iter()
        .map(|f| {
            (
                f.rule_id.as_str(),
                f.location.start_line,
                judged[&f.id].status() == "skipped",
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("iac:docker-add-url", 3, true),
            ("iac:docker-add-url", 4, false),
            ("iac:docker-env-secret", 2, true),
            ("pattern:builtin/jwt-hardcoded-secret", 2, true),
        ]
    );
    let sent = format!("{:?}", mock.requests.lock().unwrap());
    assert!(!sent.contains("wxyz"), "{sent}");
}
