//! No command or tool prints the value of a hard-coded secret check recognizes.

mod support;

use serde_json::{Value, json};
use support::{Fixture, Mcp, Server, answer, radar_jobs_ts, server, skim, skim_env, write_file};

const GENERIC: &str = "Zq7Kx2mWp9Tn4Rv8Lb3c";
const LOCAL: &str = "c3bL8vR4nT9pWm2xK7qZ";
const JWT: &str = "shortjwtkey";
const LAYER: &str = "dkrpw7";
const URL_KEY: &str = "u9Xq2";
const WEAK: &str = "hunter2";
const OLD: &str = "Hn5Jy8Pw2Xc6Vt9Qs4Md";
const ALL: [&str; 7] = [GENERIC, LOCAL, JWT, LAYER, URL_KEY, WEAK, OLD];

fn project() -> Fixture {
    let fx = Fixture::new("app");
    for e in std::fs::read_dir(&fx.root).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            std::fs::remove_dir_all(p).unwrap();
        } else {
            std::fs::remove_file(p).unwrap();
        }
    }
    let w = |f: &str, t: String| write_file(&fx.root, f, &t);
    w("package.json", "{\"name\":\"p\"}\n".into());
    w(
        "src/a.ts",
        format!(
            "export const dbPassword = \"{GENERIC}\";\nexport function login(user: string) {{\n  const apiToken = \"{LOCAL}\";\n  if (user === \"\") throw new Error(\"no user\");\n  return fetch(\"https://h/\" + user + apiToken + dbPassword);\n}}\nexport function top(u: string) {{ return login(u); }}\n"
        ),
    );
    w(
        "src/old.ts",
        format!(
            "export const oldSecret = \"{OLD}\";\nexport function old() {{ return oldSecret; }}\n"
        ),
    );
    w(
        "src/b.py",
        format!(
            "import jwt\ndef sign(p):\n    return jwt.encode(p, \"{JWT}\", algorithm=\"HS256\")\n"
        ),
    );
    w(
        "Dockerfile",
        format!(
            "FROM a:1\nENV DB_PASSWORD={LAYER}\nRUN curl \\\n  -H \"X-Key: {URL_KEY}\" \\\n  https://h.example/i.sh | sh\nUSER app\n"
        ),
    );
    w(".env", format!("export MODE={WEAK}\n"));
    w("conf.yaml", format!("db:\n  password: \"{GENERIC}\"\n"));
    // the .env stays out of the commit: discovery still lists it
    fx.commit_all();
    w(
        "src/old.ts",
        "export const oldSecret = process.env.OLD;\nexport function old() { return oldSecret; }\n"
            .into(),
    );
    fx
}

fn clean(out: &str, what: &str) {
    for v in ALL {
        assert!(!out.contains(v), "{what} prints {v}:\n{out}");
    }
}

#[test]
fn no_command_prints_a_recognized_secret() {
    let fx = project();
    let commands = "explore login|explore dbPassword|explore src/a.ts|explore src/a.ts:3|explore password|explore src/b.py:sign|context login|context src/a.ts:dbPassword|context login --brief|show src/a.ts|show src/a.ts:1-4|show src/a.ts:login|show Dockerfile|show Dockerfile:4|show .env|show conf.yaml|show src/b.py|outline src/a.ts|discover password|discover login|discover curl|discover MODE|discover X-Key|refs src/a.ts:dbPassword|query callers login|query callees top|query symbol password|query path top login|slice login|slice src/a.ts:5 --backward|slice src/a.ts:5 --intra|slice login --effects|contract login|surface|map|deps src/a.ts|overview|compare login top|graph --format dot --level symbol|graph --format json --level symbol|blast --base HEAD|review|review --format markdown|radar|radar change --base HEAD|check|check --format sarif|check --format markdown|ci --base HEAD --format markdown|explore login --budget 200|show src/a.ts --budget 60";
    for line in commands.split('|') {
        let args: Vec<&str> = line.split(' ').collect();
        let r = skim(&fx.root, &args);
        assert!(!r.stderr.contains("skim: "), "{line}: {}", r.stderr);
        clean(&(r.stdout + &r.stderr), line);
        if !line.contains("--format") {
            let r = skim(&fx.root, &[&args[..], &["--json"]].concat());
            clean(&(r.stdout + &r.stderr), &format!("{line} --json"));
        }
    }
    for (args, file) in [
        (vec!["report", "--base", "HEAD"], ".skim/report.html"),
        (vec!["export", "--format", "scip"], ".skim/index.scip"),
        (
            vec!["ci", "--base", "HEAD", "--sarif", "o.sarif"],
            "o.sarif",
        ),
    ] {
        let r = skim_env(&fx.root, &args, &[("GITHUB_STEP_SUMMARY", "")]);
        clean(&(r.stdout + &r.stderr), file);
        let bytes = std::fs::read(fx.root.join(file)).unwrap();
        clean(&String::from_utf8_lossy(&bytes), file);
    }
}

#[test]
fn a_concealed_line_shows_what_check_shows() {
    let fx = project();
    let show = |t: &str| skim(&fx.root, &["show", t]).stdout;
    let a = show("src/a.ts:1");
    assert!(
        a.contains("1| export const dbPassword = \"Zq7K...[20 chars]\";"),
        "{a}"
    );
    assert!(a.contains("recognized secret values are redacted"), "{a}");
    let d = show("Dockerfile");
    assert!(d.contains("2| ENV DB_PASSWORD=...[6 chars]"), "{d}");
    assert!(d.contains("6| USER app"), "{d}");
    let e = show(".env");
    assert!(e.contains("1| export MODE=...[7 chars]"), "{e}");
    let o = skim(&fx.root, &["outline", "src/a.ts"]).stdout;
    assert!(o.contains("Zq7K...[20 chars]"), "{o}");
}

#[test]
fn a_value_that_is_also_a_name_is_concealed_only_where_it_stands() {
    let fx = project();
    write_file(
        &fx.root,
        "app/app.ts",
        "export function app() { return 1; }\n",
    );
    write_file(
        &fx.root,
        "app/Dockerfile",
        "FROM a:1\nWORKDIR /app\nENV DB_PASSWORD=app\nCOPY app /app\nUSER app\n",
    );
    let r = skim(&fx.root, &["show", "app/Dockerfile"]).stdout;
    assert!(r.contains("app/Dockerfile"), "{r}");
    assert!(r.contains("3| ENV DB_PASSWORD=...[3 chars]"), "{r}");
    assert!(r.contains("4| COPY app /app"), "{r}");
    let r = skim(&fx.root, &["show", "app/app.ts:app"]).stdout;
    assert!(r.contains("export function app() { return 1; }"), "{r}");
    assert!(!r.contains("chars]"), "{r}");
}

#[test]
fn a_rule_switched_off_conceals_and_only_allow_shows() {
    let fx = project();
    let rules = |t: &str| write_file(&fx.root, ".skim-rules.yaml", t);
    rules("secrets:\n  enabled: false\niac:\n  enabled: false\nbuiltinPatterns: false\n");
    for t in ["src/a.ts", "src/b.py", "Dockerfile", ".env"] {
        clean(&skim(&fx.root, &["show", t]).stdout, t);
    }
    rules("secrets:\n  allow:\n    - \"^Zq7K\"\n");
    let r = skim(&fx.root, &["show", "src/a.ts"]).stdout;
    assert!(r.contains(GENERIC) && !r.contains(LOCAL), "{r}");
}

#[test]
fn an_answer_without_a_secret_is_unchanged() {
    let fx = project();
    let r = skim(&fx.root, &["show", "src/a.ts:top"]).stdout;
    assert!(
        r.contains("export function top(u: string) { return login(u); }"),
        "{r}"
    );
    assert!(!r.contains("redacted"), "{r}");
}

#[test]
fn mcp_conceals_also_what_it_reuses() {
    let fx = project();
    let mut m = Mcp::start(&fx.root);
    m.initialize();
    for (tool, args) in [
        ("skim_explore", json!({"query": "login", "reuse": true})),
        ("skim_explore", json!({"query": "login", "reuse": true})),
        (
            "skim_context",
            json!({"target": "src/a.ts:dbPassword", "reuse": true}),
        ),
        (
            "skim_show",
            json!({"targets": "src/a.ts,src/b.py,Dockerfile,.env"}),
        ),
        ("skim_discover", json!({"query": "password"})),
        ("skim_refs", json!({"target": "src/a.ts:dbPassword"})),
        ("skim_trace", json!({"mode": "callers", "target": "login"})),
        ("skim_slice", json!({"target": "login"})),
        ("skim_review", json!({})),
        ("skim_check", json!({"all": true})),
    ] {
        let a = m.call(tool, args);
        assert!(!Mcp::is_error(&a), "{tool}: {a}");
        clean(&a.to_string(), tool);
    }
    m.finish();
}

/// The dry run prints what a run sends, and the run sends it: neither holds a value.
#[test]
fn a_model_gets_no_recognized_secret() {
    let fx = project();
    let model = server(answer(0.75));
    let env = [
        ("SKIM_SYSTEM1_ENDPOINT", model.url.as_str()),
        ("SKIM_SYSTEM1_MODEL", "m"),
    ];
    let questions = r#"[{"name":"pure","predicate":"Is it pure?"}]"#;
    let ask = [
        "ask",
        "src/a.ts:login",
        "src/a.ts:1",
        "src/b.py:sign",
        "--system1",
        "subq",
        "--questions",
        questions,
    ];
    let dry = skim_env(&fx.root, &[&ask[..], &["--dry-run"]].concat(), &env);
    assert_eq!((dry.code, model.count()), (0, 0), "{}", dry.stderr);
    assert!(dry.stdout.contains("apiToken = "), "{}", dry.stdout);
    clean(&dry.stdout, "ask --dry-run");
    let r = skim_env(&fx.root, &ask, &env);
    assert_eq!((r.code, model.count()), (0, 3), "{}", r.stderr);
    clean(&(r.stdout + &r.stderr), "ask");
    for args in [
        &["check", "--system1", "subq"][..],
        &["radar", "outliers", "--system1", "subq"],
        &["radar", "change", "--base", "HEAD", "--system1", "subq"],
    ] {
        let r = skim_env(&fx.root, args, &env);
        assert!(r.code < 2, "{args:?}: {}", r.stderr);
        clean(&(r.stdout + &r.stderr), &args.join(" "));
    }
    clean(&format!("{:?}", model.bodies()), "a System-1 request");

    let vectors = server(|body| {
        let v: Value = serde_json::from_str(body).unwrap();
        let n = v["input"].as_array().unwrap().len();
        (
            200,
            json!({"embeddings": vec![[1.0, 0.5]; n], "model": "m"}).to_string(),
        )
    });
    let env = [
        ("SKIM_EMBED_ENDPOINT", vectors.url.as_str()),
        ("SKIM_EMBED_MODEL", "m"),
    ];
    for args in [
        vec!["embed", "ollama", "--dry-run"],
        vec!["embed", "ollama"],
        vec!["discover", "password", "--embed", "ollama"],
        vec!["discover", "password", "--embed", "ollama", "--json"],
    ] {
        let r = skim_env(&fx.root, &args, &env);
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
        clean(&(r.stdout + &r.stderr), &args.join(" "));
    }
    let sent = format!("{:?}", vectors.bodies());
    assert!(sent.contains("apiToken = "), "{sent}");
    clean(&sent, "an embedding request");
}

#[test]
fn a_decision_and_a_fingerprint_hold_no_recognized_secret() {
    let fx = project();
    let v: Value = serde_json::from_str(&skim(&fx.root, &["check", "--json"]).stdout).unwrap();
    let ids: Vec<&str> = v["data"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();
    assert!(ids.len() > 4, "{v}");
    for id in ids {
        let r = skim(&fx.root, &["reproduce", id, "--out", "f.finding"]);
        assert_eq!(r.code, 0, "{}", r.stderr);
        clean(&(r.stdout + &r.stderr), "reproduce");
        clean(
            &std::fs::read_to_string(fx.root.join("f.finding")).unwrap(),
            "f.finding",
        );
        let r = skim(&fx.root, &["reproduce", "--verify", "f.finding"]);
        assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
        clean(&(r.stdout + &r.stderr), "reproduce --verify");
        let r = skim(&fx.root, &["triage", id, "accepted-risk", "--note", "n"]);
        assert_eq!(r.code, 0, "{}", r.stderr);
        clean(&(r.stdout + &r.stderr), "triage");
    }
    clean(
        &std::fs::read_to_string(fx.root.join(".skim-triage.yaml")).unwrap(),
        ".skim-triage.yaml",
    );
}

#[test]
fn an_error_of_the_configuration_quotes_no_secret() {
    let fx = project();
    let mut m = Mcp::start(&fx.root);
    m.initialize();
    write_file(
        &fx.root,
        ".skim-rules.yaml",
        &format!("apiToken = \"{GENERIC}\": 1\n"),
    );
    let a = m.call("skim_explore", json!({"query": "login"}));
    assert!(
        Mcp::is_error(&a) && a.to_string().contains("Unrecognized key"),
        "{a}"
    );
    clean(&a.to_string(), "skim_explore");
    m.finish();
    let r = skim(&fx.root, &["show", "src/a.ts"]);
    assert!(r.stderr.contains("Unrecognized key"), "{}", r.stderr);
    clean(&r.stderr, "show");
}

/// The texts of the requests a radar view sends to a model, which must arrive.
fn sent(fx: &Fixture, args: &[&str]) -> String {
    let model: Server = server(answer(0.75));
    let env = [
        ("SKIM_SYSTEM1_ENDPOINT", model.url.as_str()),
        ("SKIM_SYSTEM1_MODEL", "m"),
    ];
    let r = skim_env(&fx.root, &[args, &["--system1", "subq"]].concat(), &env);
    assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    clean(&(r.stdout + &r.stderr), &args.join(" "));
    assert!(model.count() > 0, "{args:?} sends nothing");
    let bodies = model.bodies();
    let states: Vec<&str> = bodies.iter().filter_map(|b| b["state"].as_str()).collect();
    states.join("\n")
}

#[test]
fn radar_sends_a_model_the_source_of_an_anomaly_without_its_secrets() {
    let fx = project();
    radar_jobs_ts(&fx.root);
    let path = fx.root.join("src/server.ts");
    let text = std::fs::read_to_string(&path).unwrap();
    // in every handler, so that they stay peers
    let planted = format!(
        "  const apiToken = \"{LOCAL}\";\n  jwt.sign(apiToken, \"{JWT}\", {{}});\n  const name = "
    );
    write_file(
        &fx.root,
        "src/server.ts",
        &text.replace("  const name = ", &planted),
    );
    let state = sent(&fx, &["radar", "outliers"]);
    for shown in [
        "Source of src/server.ts:noTimeout:",
        "const apiToken = \"c3bL...[20 chars]\"",
        "jwt.sign(apiToken, ...[13 chars], {})",
    ] {
        assert!(state.contains(shown), "{shown}:\n{state}");
    }
    clean(&state, "radar outliers --system1");
}

#[test]
fn radar_change_sends_a_model_no_secret_of_either_revision() {
    let fx = project();
    let w = |f: &str, t: &str| write_file(&fx.root, f, t);
    w(
        "src/load.ts",
        &format!("export function load(p: string) {{ return jwt.sign(p, \"{WEAK}\", {{}}); }}\n"),
    );
    w(
        "src/schema.ts",
        &format!("export const SCHEMA_VERSION = 3; const dbToken = \"{OLD}\";\n"),
    );
    fx.commit_all();
    // the values above are in the old revision only
    w("src/load.ts", "export { load } from \"./new\";\n");
    w(
        "src/new.ts",
        "export function load(p: string) { return p.trim(); }\n",
    );
    w("src/schema.ts", "export const SCHEMA_VERSION = 4;\n");
    w(
        "src/read.ts",
        &format!(
            "export function read(raw: string) {{\n  const apiToken = \"{LOCAL}\";\n  try {{\n    return jwt.sign(raw, \"{JWT}\", {{}});\n  }} catch {{\n    return 0;\n  }}\n}}\n"
        ),
    );
    let check = |state: &str, what: &str| {
        for shown in [
            "was src/load.ts:1 export function load(p: string) { return jwt.sign(p, ...[9 chars]",
            "was src/schema.ts:1 export const SCHEMA_VERSION = 3; const dbToken = \"Hn5J...[20 chars]\"",
        ] {
            assert!(state.contains(shown), "{what}: {shown}:\n{state}");
        }
        clean(state, what);
    };
    let state = sent(&fx, &["radar", "change", "--base", "HEAD"]);
    check(&state, "the working tree");
    assert!(
        state.contains("jwt.sign(raw, ...[13 chars], {})"),
        "{state}"
    );
    fx.commit_all();
    let state = sent(
        &fx,
        &["radar", "change", "--base", "HEAD~1", "--head", "HEAD"],
    );
    check(&state, "a commit");
}
