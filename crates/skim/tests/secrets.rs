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

/// The words the search index makes of a value.
fn searched(value: &str) -> String {
    skim::store::search::words(value).join(" ")
}

/// Every file under .skim, also the log of an open index, without these values.
fn unstored(fx: &Fixture, values: &[&str], when: &str) {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out)
            } else {
                out.push(p)
            }
        }
    }
    let mut files = Vec::new();
    walk(&fx.root.join(".skim"), &mut files);
    assert!(files.iter().any(|f| f.ends_with("skim.db")), "{when}");
    for f in files {
        let bytes = std::fs::read(&f).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for v in values {
            assert!(
                !text.contains(v) && !text.contains(&searched(v)),
                "{when}: {} holds {v}",
                f.display()
            );
            // the words the search index keeps apart from the text; their ends are stemmed
            for w in skim::store::search::words(v) {
                if w.len() >= 8 {
                    assert!(
                        !text.contains(&w[..w.len() - 3]),
                        "{when}: {} holds a word of {v}",
                        f.display()
                    );
                }
            }
        }
    }
}

fn symbol(fx: &Fixture, id: &str) -> skim_core::model::SymbolFact {
    let path = fx.root.join(".skim/skim.db");
    let store = skim::store::open_readonly(path.to_str().unwrap())
        .unwrap()
        .unwrap();
    store.get_symbol(id).unwrap().unwrap()
}

/// A constant, files that carry and quote its value, and a comment.
fn carried(fx: &Fixture, value: &str) {
    write_file(
        &fx.root,
        "src/keys.ts",
        &format!(
            "/** Was token = \"{OLD}\" before. */\nexport const apiToken = \"{value}\";\nexport function ask() {{ return fetch(\"https://h/x?k={value}\"); }}\n"
        ),
    );
    write_file(
        &fx.root,
        "src/use.ts",
        "import { apiToken } from \"./keys\";\nexport const again = apiToken;\n",
    );
}

#[test]
fn no_file_of_the_index_holds_a_recognized_secret() {
    let fx = project();
    carried(&fx, LOCAL);
    fx.commit_all();
    write_file(&fx.root, "src/more.ts", "export const more = 1;\n");
    let fine = |r: &support::Run, line: &str| {
        assert!(!r.stderr.contains("skim: "), "{line}: {}", r.stderr)
    };
    for line in [
        "index",
        "check",
        "review",
        "blast --base HEAD",
        "radar change --base HEAD",
        "ci --base HEAD",
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        fine(&skim(&fx.root, &args), line);
        unstored(&fx, &ALL, line);
    }
    // while the index is open its log is there
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let mut explore = |query: &str| {
        let a = mcp.call("skim_explore", json!({"query": query}));
        assert!(!Mcp::is_error(&a) && !Mcp::text(&a).is_empty(), "{a}");
    };
    explore("ask");
    write_file(
        &fx.root,
        "src/old.ts",
        &format!("export const oldSecret = \"{OLD}\";\n"),
    );
    explore("oldSecret");
    unstored(&fx, &ALL, "an open index");
}

#[test]
fn a_value_that_becomes_a_secret_leaves_what_was_stored_of_it() {
    let fx = project();
    let value = "Tb6Yq1Rm8Wd3Kz5Hs9Lf";
    write_file(
        &fx.root,
        "src/keys.ts",
        &format!("export const plain = \"{value}\";\n"),
    );
    write_file(
        &fx.root,
        "src/quote.ts",
        &format!("/** Like {value} here. */\nexport const quote = \"{value}\";\n"),
    );
    fx.commit_all();
    skim(&fx.root, &["blast", "--base", "HEAD"]);
    assert!(symbol(&fx, "src/quote.ts#quote").signature.contains(value));
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let mut explore = |query: &str| {
        let a = mcp.call("skim_explore", json!({"query": query}));
        assert!(!Mcp::is_error(&a) && !Mcp::text(&a).is_empty(), "{a}");
    };
    explore("quote");
    write_file(
        &fx.root,
        "src/keys.ts",
        &format!("export const apiToken = \"{value}\";\n"),
    );
    explore("quote");
    unstored(&fx, &[value], "after the rename");
    skim(&fx.root, &["blast", "--base", "HEAD"]);
    unstored(&fx, &[value], "a revision where it was none");
}

/// The old pages stay while a process reads them, and go with the next run after that, though the process is open.
#[test]
fn old_pages_another_process_read_are_removed_by_the_next_run() {
    let fx = project();
    let value = "Tb6Yq1Rm8Wd3Kz5Hs9Lf";
    let declare = |name: &str| {
        write_file(
            &fx.root,
            "src/keys.ts",
            &format!("export const {name} = \"{value}\";\n"),
        );
    };
    let index = || {
        let r = skim(&fx.root, &["index"]);
        assert_eq!(r.code, 0, "{}", r.stderr);
    };
    declare("plain");
    index();
    // an open process: else the last one to close the index removes them
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let a = mcp.call("skim_explore", json!({"query": "plain"}));
    assert!(!Mcp::is_error(&a), "{a}");
    let path = fx.root.join(".skim/skim.db");
    let reader = skim::store::open_readonly(path.to_str().unwrap())
        .unwrap()
        .unwrap();
    reader
        .transaction(|| {
            assert!(reader.get_symbol("src/keys.ts#plain")?.is_some());
            declare("apiToken");
            index();
            // a file just edited is noted anew by each run: wait, so that the run after the reader has nothing to write
            std::thread::sleep(std::time::Duration::from_millis(
                skim::index::RACY_MS as u64 + 500,
            ));
            index();
            index();
            assert!(reader.get_symbol("src/keys.ts#plain")?.is_some());
            Ok::<_, skim::store::StoreError>(())
        })
        .unwrap();
    index();
    unstored(&fx, &[value], "after the reader");
    drop(reader);
    mcp.finish();
}

#[test]
fn another_secret_is_another_signature_also_where_it_is_only_carried() {
    let fx = project();
    carried(&fx, LOCAL);
    fx.commit_all();
    // the same first characters and length: both are shown as one text
    let other = "c3bLWr5yT8kQe4Zn7VdS";
    carried(&fx, other);
    let r = skim(&fx.root, &["blast", "--base", "HEAD", "--json"]);
    clean(&r.stdout, "blast");
    assert!(!r.stdout.contains(other), "{}", r.stdout);
    let (b, h) = {
        let base = std::fs::read_dir(fx.root.join(".skim"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("base-")
            })
            .unwrap();
        let base = skim::store::open_readonly(base.to_str().unwrap())
            .unwrap()
            .unwrap();
        (
            base.get_symbol("src/use.ts#again").unwrap().unwrap(),
            symbol(&fx, "src/use.ts#again"),
        )
    };
    assert_eq!(b.signature, h.signature);
    assert!(!b.same_signature(&h) && !b.concealed.is_empty());
    for (mark, what) in [(&b.concealed, "base"), (&h.concealed, "head")] {
        for line in [
            "blast --base HEAD --json",
            "outline src/use.ts --json",
            "review --json",
        ] {
            let r = skim(&fx.root, &line.split(' ').collect::<Vec<_>>());
            assert!(
                !r.stdout.contains(&mark[..12]),
                "{line} prints the mark of {what}"
            );
        }
    }
}

#[test]
fn no_mark_outlives_the_file_that_declared_the_value() {
    let fx = project();
    carried(&fx, LOCAL);
    skim(&fx.root, &["index"]);
    let mark = symbol(&fx, "src/use.ts#again").concealed;
    assert!(!mark.is_empty());
    std::fs::remove_file(fx.root.join("src/keys.ts")).unwrap();
    skim(&fx.root, &["index"]);
    assert_eq!(symbol(&fx, "src/use.ts#again").concealed, "");
    unstored(&fx, &[&mark[..12]], "after the file is gone");
}

#[test]
fn stored_text_follows_the_allow_list() {
    let fx = project();
    carried(&fx, LOCAL);
    let signature = || {
        let r = skim(&fx.root, &["index"]);
        assert!(!r.stderr.contains("skim: "), "{}", r.stderr);
        symbol(&fx, "src/use.ts#again").signature
    };
    assert!(!signature().contains(LOCAL));
    write_file(
        &fx.root,
        ".skim-rules.yaml",
        &format!("secrets:\n  allow: [\"^{LOCAL}$\"]\n"),
    );
    assert!(signature().contains(LOCAL));
    std::fs::remove_file(fx.root.join(".skim-rules.yaml")).unwrap();
    assert!(!signature().contains(LOCAL));
    unstored(&fx, &ALL, "after the allowance is gone");
}

#[test]
fn revision_indexes_of_another_build_are_removed_but_nothing_else() {
    let fx = project();
    let dir = fx.root.join(".skim");
    std::fs::create_dir_all(&dir).unwrap();
    let key = "a".repeat(40);
    let dead = {
        let mut c = std::process::Command::new("true").spawn().unwrap();
        c.wait().unwrap();
        c.id()
    };
    let gone = [
        format!("base-{key}.db"),
        format!("head-{key}.db"),
        format!("base-{key}.db.{dead}-0.partial"),
    ];
    let kept = [
        format!("base-{key}.db.{}-0.partial", std::process::id()),
        "notes.db".into(),
        format!("base-{key}.txt"),
        "base-notes.db".into(),
        "head-of-line.db".into(),
    ];
    for f in gone.iter().chain(&kept) {
        std::fs::write(dir.join(f), LOCAL).unwrap();
    }
    std::os::unix::fs::symlink(dir.join("notes.db"), dir.join("head-link.db")).unwrap();
    skim(&fx.root, &["index"]);
    for f in &gone {
        assert!(!dir.join(f).exists(), "{f}");
    }
    for f in kept.iter().map(String::as_str).chain(["head-link.db"]) {
        assert!(dir.join(f).exists(), "{f}");
    }
}

/// A URL under a key that names a credential is an endpoint: its calls keep their host and their route.
#[test]
fn an_endpoint_under_a_credential_key_keeps_its_link() {
    let fx = project();
    let w = |f: &str, t: &str| write_file(&fx.root, f, t);
    w(
        "orders/package.json",
        "{\"name\":\"orders\",\"dependencies\":{\"express\":\"4\"}}",
    );
    w(
        "orders/src/s.ts",
        "import express from \"express\";\nconst app = express();\napp.get(\"/api/orders/:id\", (q, r) => r.send(\"x\"));\n",
    );
    let urls = [
        "http://orders:8080/api/orders/7",
        "https://orders:8443/api/orders/latest",
        "http://orders.internal/api/orders/list?limit=20&sort=created",
        "/api/orders/latest-items",
        "/api/orders/7?limit=20&sort=created",
    ];
    let mut text = String::from("import requests\nORDER_TOKEN_URL = \"/api/orders/latest\"\n");
    for (i, u) in urls.iter().enumerate() {
        for key in ["authUrl", "tokenEndpoint", "apiKeyUrl"] {
            text += &format!(
                "def {key}_{i}():\n    {key} = \"{u}\"\n    return requests.get(\"{u}\", {key}=\"{u}\")\n"
            );
        }
    }
    text += "def part(id):\n    return requests.get(f\"http://orders:8080/api/orders/{id}\", token_url=\"/api/orders/latest\")\n";
    w("web/c.py", &text);
    let r = skim(&fx.root, &["index"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let path = fx.root.join(".skim/skim.db");
    let store = skim::store::open_readonly(path.to_str().unwrap())
        .unwrap()
        .unwrap();
    let dump = store.dump().unwrap().to_json();
    let dump: Value = serde_json::from_str(&dump).unwrap();
    let of = |table: &str, id: &str, key: &str, column: &str| -> Vec<String> {
        dump[table]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r[key] == id)
            .map(|r| r[column].as_str().unwrap().to_string())
            .collect()
    };
    let route = "route:orders GET /api/orders/{}".to_string();
    let linked = |id: &str| of("edges", id, "from_id", "to_id").contains(&route);
    for (i, u) in urls.iter().enumerate() {
        for key in ["authUrl", "tokenEndpoint", "apiKeyUrl"] {
            let id = format!("web/c.py#{key}_{i}");
            assert_eq!(of("effects", &id, "symbol_id", "target"), [*u], "{id}");
            assert!(linked(&id), "{id} {u}");
        }
    }
    assert!(linked("web/c.py#part"));
}

/// An answer that shows what was concealed when it was stored says so, another answer does not.
#[test]
fn an_answer_with_stored_redactions_says_so() {
    let fx = project();
    carried(&fx, LOCAL);
    let told = |out: &str| out.matches("secret values are redacted").count();
    for (line, shown) in [
        ("outline src/keys.ts", true),
        ("outline src/use.ts", true),
        ("surface", true),
        ("check", true),
        ("outline src/old.ts", false),
        ("deps src/use.ts", false),
    ] {
        for json in [&[][..], &["--json"]] {
            let args: Vec<&str> = line.split(' ').chain(json.iter().copied()).collect();
            let out = skim(&fx.root, &args).stdout;
            assert_eq!(out.contains(" chars]"), shown, "{args:?} {out}");
            assert_eq!(told(&out), usize::from(shown), "{args:?} {out}");
        }
    }
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    for (file, shown) in [("src/use.ts", true), ("src/old.ts", false)] {
        let r = mcp.call("skim_explore", json!({ "query": file }));
        assert!(!Mcp::is_error(&r), "{r}");
        assert_eq!(told(&r.to_string()) > 0, shown, "{r}");
    }
    mcp.finish();
}

/// A value with a word that is found in the search index.
const WORDY: &str = "Q7wzxkvjqphgt4Rm8Wd3Kz5";
const WORDY2: &str = "Q7jqvxkzwpfhd4Rm8Wd3Kz5";

fn indexed(fx: &Fixture) -> support::Run {
    let r = skim(&fx.root, &["index"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    r
}

/// The facts and the search text of the index, without the findings, which only check writes.
fn facts(fx: &Fixture) -> (String, Vec<String>) {
    let path = fx.root.join(".skim/skim.db");
    let store = skim::store::open_readonly(path.to_str().unwrap())
        .unwrap()
        .unwrap();
    let mut st = store
        .db
        .prepare("SELECT s.id || '|' || t.name || '|' || t.scope || '|' || t.signature || '|' || t.doc FROM symbols s JOIN symbol_text t ON t.rowid = s.rowid ORDER BY s.id")
        .unwrap();
    let text = st.query_map([], |r| r.get(0)).unwrap();
    let text = text.collect::<Result<_, _>>().unwrap();
    let mut dump: Value = serde_json::from_str(&store.dump().unwrap().to_json()).unwrap();
    dump.as_object_mut().unwrap().remove("findings");
    (dump.to_string(), text)
}

/// The index equals one made anew of a copy of the same files.
fn as_fresh(fx: &Fixture, when: &str) {
    let copy = Fixture::new("app");
    std::fs::remove_dir_all(&copy.root).unwrap();
    let cp = std::process::Command::new("cp")
        .arg("-R")
        .args([&fx.root, &copy.root])
        .status()
        .unwrap();
    assert!(cp.success());
    std::fs::remove_dir_all(copy.root.join(".skim")).unwrap();
    indexed(&copy);
    let (now, fresh) = (facts(fx), facts(&copy));
    assert!(now == fresh, "{when}:\n{now:#?}\nfresh:\n{fresh:#?}");
}

/// A route, a call of it, a decorator, a comment and a constant with this value; none declares a secret.
fn quoted(fx: &Fixture, value: &str) {
    let w = |f: &str, t: String| write_file(&fx.root, f, &t);
    w(
        "package.json",
        "{\"name\":\"p\",\"dependencies\":{\"express\":\"4\"}}\n".into(),
    );
    w(
        "src/srv.ts",
        format!(
            "import express from \"express\";\nconst app = express();\nexport function hook(q: any, r: any) {{ r.json(1); }}\napp.get(\"/hooks/{value}/x\", hook);\n"
        ),
    );
    w(
        "src/quote.ts",
        format!(
            "/** Like {value} here. */\nexport const quote = \"{value}\";\nexport async function call() {{ return fetch(\"/hooks/{value}/x\"); }}\n"
        ),
    );
    w(
        "src/deco.py",
        format!(
            "import reg\n@reg.on(\"{value}\")\ndef handler():\n    \"\"\"Of {value}.\"\"\"\n    return 1\n"
        ),
    );
}

#[test]
fn a_revision_still_built_when_a_value_becomes_a_secret_is_removed_later() {
    let fx = project();
    quoted(&fx, WORDY);
    fx.commit_all();
    skim(&fx.root, &["blast", "--base", "HEAD"]);
    let dir = fx.root.join(".skim");
    let built = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("base-")
        })
        .unwrap();
    // as if this process still built it
    let partial = std::path::PathBuf::from(format!(
        "{}.{}-0.partial",
        built.display(),
        std::process::id()
    ));
    std::fs::rename(&built, &partial).unwrap();
    write_file(
        &fx.root,
        "src/dec.ts",
        &format!("export const apiToken = \"{WORDY}\";\n"),
    );
    indexed(&fx);
    assert!(partial.exists(), "a running build is left");
    std::fs::rename(&partial, &built).unwrap();
    indexed(&fx);
    unstored(&fx, &[WORDY], "after the build has ended");
}

#[test]
fn a_change_of_policy_leaves_neither_a_value_nor_its_words() {
    let rules = [
        // an allowance goes
        (
            format!("secrets:\n  allow: [\"^{WORDY}$\"]\n"),
            String::new(),
            "apiToken",
        ),
        // a rule that redacts comes
        (
            String::new(),
            "patterns:\n  - id: marked\n    language: typescript\n    pattern: 'mark($V)'\n    message: marked\n    redact: [V]\n".to_string(),
            "plain",
        ),
    ];
    for (before, after, name) in &rules {
        for more in [0, 3, 20] {
            let fx = project();
            quoted(&fx, WORDY);
            write_file(
                &fx.root,
                "src/dec.ts",
                &format!(
                    "export const {name} = mark(\"{WORDY}\");\nexport const apiToken = {};\n",
                    if *name == "apiToken" {
                        format!("\"{WORDY}\"")
                    } else {
                        "1".into()
                    }
                )
                .replacen("apiToken = mark", "marked = mark", 1),
            );
            for i in 0..more {
                write_file(
                    &fx.root,
                    &format!("src/m{i}.ts"),
                    &format!("/** Number {i}. */\nexport const m{i} = {i};\n"),
                );
            }
            write_file(&fx.root, ".skim-rules.yaml", before);
            indexed(&fx);
            assert!(
                symbol(&fx, "src/quote.ts#quote").signature.contains(WORDY),
                "{name}: not stored before"
            );
            let mut mcp = Mcp::start(&fx.root);
            mcp.initialize();
            mcp.call("skim_explore", json!({"query": "hook"}));
            write_file(&fx.root, ".skim-rules.yaml", after);
            indexed(&fx);
            unstored(&fx, &[WORDY], &format!("{name}, {more} more files"));
            mcp.finish();
        }
    }
}

#[test]
fn facts_equal_a_fresh_index_when_a_secret_is_none_again() {
    let fx = project();
    quoted(&fx, WORDY);
    let dec = fx.root.join("src/dec.ts");
    let text = format!("export const apiToken = \"{WORDY}\";\n");
    write_file(&fx.root, "src/dec.ts", &text);
    indexed(&fx);
    unstored(&fx, &[WORDY], "declared");
    std::fs::remove_file(&dec).unwrap();
    indexed(&fx);
    assert!(symbol(&fx, "src/quote.ts#quote").signature.contains(WORDY));
    as_fresh(&fx, "after the declaration is gone");
}

/// A value that only a file outside the index declares is concealed in what is stored, and an edit of that file alone
/// takes effect with the next command.
#[test]
fn a_secret_of_a_file_that_is_not_indexed_is_not_stored() {
    let fx = project();
    quoted(&fx, WORDY);
    write_file(
        &fx.root,
        "src/other.ts",
        &format!("export const other = \"{WORDY2}\";\n"),
    );
    fx.commit_all();
    // the ignore file of who runs the test may name .env
    fx.git(&["config", "core.excludesFile", "/dev/null"]);
    skim(&fx.root, &["blast", "--base", "HEAD"]);
    let shown = |id: &str, v: &str| symbol(&fx, id).signature.contains(v);
    let (quote, other) = ("src/quote.ts#quote", "src/other.ts#other");
    assert!(shown(quote, WORDY) && shown(other, WORDY2));
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let mut explore = |query: &str| {
        let a = mcp.call("skim_explore", json!({"query": query}));
        assert!(!Mcp::is_error(&a), "{a}");
        Mcp::text(&a).to_string()
    };
    explore("quote");
    for (file, text) in [
        (".env", format!("API_TOKEN={WORDY}\n")),
        ("more.json", format!("{{\"apiToken\": \"{WORDY}\"}}\n")),
        ("more.yaml", format!("db:\n  api_token: \"{WORDY}\"\n")),
        ("app.properties", format!("api.token={WORDY}\n")),
    ] {
        write_file(&fx.root, ".env", "");
        write_file(&fx.root, file, &text);
        assert!(!explore("quote").contains(WORDY), "{file}");
        unstored(&fx, &[WORDY], file);
        as_fresh(&fx, file);
        // the same size, at once
        write_file(&fx.root, file, &text.replace(WORDY, WORDY2));
        assert!(!explore("other").contains(WORDY2), "{file}");
        assert!(shown(quote, WORDY) && !shown(other, WORDY2), "{file}");
        as_fresh(&fx, file);
        let moved = format!("moved/{file}");
        std::fs::create_dir_all(fx.root.join("moved")).unwrap();
        std::fs::rename(fx.root.join(file), fx.root.join(&moved)).unwrap();
        indexed(&fx);
        unstored(&fx, &[WORDY2], &moved);
        std::fs::remove_file(fx.root.join(&moved)).unwrap();
        indexed(&fx);
        assert!(shown(other, WORDY2), "{file} is gone");
        as_fresh(&fx, "gone");
    }
    write_file(
        &fx.root,
        "conf/local.yaml",
        &format!("api_token: \"{WORDY}\"\n"),
    );
    skim(&fx.root, &["blast", "--base", "HEAD"]);
    unstored(&fx, &[WORDY], "a revision beside another file");
    write_file(&fx.root, ".gitignore", "conf/\n.skim/\n");
    indexed(&fx);
    assert!(shown(quote, WORDY), "an ignored file is not scanned");
    as_fresh(&fx, "ignored");
}

#[test]
fn a_file_that_cannot_be_read_is_named_and_stops_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let fx = project();
    quoted(&fx, WORDY);
    write_file(&fx.root, "local.yaml", &format!("api_token: \"{WORDY}\"\n"));
    indexed(&fx);
    let mode = |m| {
        let p = std::fs::Permissions::from_mode(m);
        std::fs::set_permissions(fx.root.join("local.yaml"), p).unwrap();
    };
    mode(0o000);
    if std::fs::read(fx.root.join("local.yaml")).is_ok() {
        return; // root reads it all the same
    }
    for args in [&["index"][..], &["explore", "quote"], &["check"]] {
        let r = skim(&fx.root, args);
        assert!(!r.stderr.contains("skim: "), "{args:?}: {}", r.stderr);
        if args[0] != "check" {
            let said = format!("{}{}", r.stdout, r.stderr);
            assert!(
                said.contains("cannot be read: local.yaml"),
                "{args:?}: {said}"
            );
        }
    }
    unstored(&fx, &[WORDY], "what was concealed stays so");
    // another secret goes meanwhile
    write_file(&fx.root, "conf.yaml", "db: 1\n");
    indexed(&fx);
    unstored(&fx, &[WORDY], "also when another secret is gone");
    // what is written now cannot know the value: it goes once the file is read again
    let quote = std::fs::read_to_string(fx.root.join("src/quote.ts")).unwrap();
    write_file(
        &fx.root,
        "src/quote.ts",
        &format!("{quote}export const n = 1;\n"),
    );
    indexed(&fx);
    mode(0o644);
    let r = indexed(&fx);
    assert!(!format!("{}{}", r.stdout, r.stderr).contains("cannot be read"));
    unstored(&fx, &[WORDY], "readable again");
    as_fresh(&fx, "readable again");
}

#[test]
fn a_line_is_cut_after_its_secret_is_concealed() {
    let fx = project();
    write_file(
        &fx.root,
        "src/dec.ts",
        &format!("export const apiToken = \"{WORDY}\";\n"),
    );
    for cut in [2, 5, 10, 16] {
        let start = "export const link = \"http://h/";
        let pad = "a/".repeat(200)[..200 - start.len() - cut].to_string();
        write_file(
            &fx.root,
            "src/long.ts",
            &format!("{start}{pad}{WORDY}/tail\";\n"),
        );
        let r = skim(&fx.root, &["discover", "http", "--in", "strings"]);
        assert!(r.stdout.contains("src/long.ts"), "{}", r.stdout);
        assert!(!r.stdout.contains(&WORDY[..5]), "{cut}: {}", r.stdout);
    }
}

/// A new rule also counts for files outside the index that did not change.
#[test]
fn a_change_of_policy_reads_the_files_that_are_not_indexed_again() {
    let fx = project();
    quoted(&fx, WORDY);
    write_file(&fx.root, "local.yaml", &format!("api_token: \"{WORDY}\"\n"));
    let rules = |t: &str| write_file(&fx.root, ".skim-rules.yaml", t);
    rules(&format!("secrets:\n  allow: [\"^{WORDY}$\"]\n"));
    indexed(&fx);
    // so that the file is trusted by its stat
    std::thread::sleep(std::time::Duration::from_millis(
        skim::index::RACY_MS as u64 + 500,
    ));
    indexed(&fx);
    assert!(symbol(&fx, "src/quote.ts#quote").signature.contains(WORDY));
    rules("");
    indexed(&fx);
    unstored(&fx, &[WORDY], "the allowance is gone");
    as_fresh(&fx, "the allowance is gone");
}

/// The project of quoted() as a repository that ignores its env files, whatever the ignore file of who runs the test.
fn ignoring(value: &str) -> Fixture {
    let fx = project();
    quoted(&fx, value);
    std::fs::remove_file(fx.root.join(".env")).unwrap();
    fx.commit_all();
    fx.git(&["config", "core.excludesFile", "/dev/null"]);
    write_file(&fx.root, ".gitignore", ".skim/\n.env\n.env.*\nbuilt/\n");
    fx.git(&["add", "-A"]);
    fx.git(&["commit", "-q", "-m", "chore: ignore env files"]);
    fx
}

/// Every command and tool that reads the project, without these values and without the content of an env file.
fn unshown(fx: &Fixture, values: &[&str], mcp: &mut Mcp) {
    let quiet = |out: &str, what: &str| {
        for v in values.iter().chain(&["ONLY_ENV_KEY"]) {
            assert!(!out.contains(v), "{what} prints {v}:\n{out}");
        }
    };
    let commands = "index|explore|explore quote|explore src/quote.ts|explore src/quote.ts --depth deep|explore .env|context src/quote.ts:quote|context call --brief|show src/quote.ts|show src/srv.ts|show src/deco.py|show .env|outline src/quote.ts|outline .env|discover quote|discover hooks|discover env|discover Like --in comments|refs src/quote.ts:quote|query symbol quote|query callers hook|slice call|slice call --effects|contract call|surface|map|deps src/quote.ts|deps .env|overview|compare call hook|graph --format json --level symbol|graph --format dot --level file|radar|check --all|check --format sarif|report|export --format scip|blast --base HEAD|review|review --format markdown|ci --base HEAD|radar change --base HEAD";
    for line in commands.split('|') {
        for json in [false, true] {
            let mut args: Vec<&str> = line.split(' ').collect();
            if json {
                if line.contains("--format") {
                    continue;
                }
                args.push("--json");
            }
            let r = skim(&fx.root, &args);
            quiet(&(r.stdout + &r.stderr), &args.join(" "));
        }
    }
    // whether the tool answers: an env file is no file of the workspace to those that show one
    for (tool, args, answers) in [
        ("skim_explore", json!({"query": "quote"}), true),
        ("skim_explore", json!({"query": ".env"}), true),
        (
            "skim_context",
            json!({"target": "src/quote.ts:quote"}),
            true,
        ),
        ("skim_show", json!({"targets": "src/quote.ts"}), true),
        ("skim_show", json!({"targets": ".env"}), false),
        ("skim_discover", json!({"query": "hooks"}), true),
        ("skim_refs", json!({"target": "src/quote.ts:quote"}), true),
        ("skim_slice", json!({"target": "src/quote.ts:call"}), true),
        (
            "skim_trace",
            json!({"mode": "contract", "target": "src/quote.ts:call"}),
            true,
        ),
        ("skim_trace", json!({"mode": "surface"}), true),
        (
            "skim_trace",
            json!({"mode": "graph", "level": "symbol", "format": "json"}),
            true,
        ),
        ("skim_check", json!({"all": true}), true),
        ("skim_audit", json!({}), true),
        ("skim_review", json!({}), true),
    ] {
        let a = mcp.call(tool, args.clone());
        assert_eq!(!Mcp::is_error(&a), answers, "{tool} {args}: {a}");
        quiet(&a.to_string(), tool);
    }
    unstored(fx, values, "after every command");
    let path = fx.root.join(".skim/skim.db");
    let store = skim::store::open_readonly(path.to_str().unwrap())
        .unwrap()
        .unwrap();
    let dump = store.dump().unwrap().to_json();
    assert!(!dump.contains(".env"), "a fact names an env file");
    for f in ["index.scip", "report.html"] {
        if let Ok(bytes) = std::fs::read(fx.root.join(".skim").join(f)) {
            assert!(!String::from_utf8_lossy(&bytes).contains(".env\""), "{f}");
        }
    }
}

#[test]
fn a_value_only_an_ignored_env_file_declares_is_neither_stored_nor_shown() {
    for file in [".env", ".env.local", "pkg/api/.env", "only/.env.production"] {
        let fx = ignoring(WORDY);
        write_file(&fx.root, "pkg/api/index.ts", "export const api = 1;\n");
        skim(&fx.root, &["blast", "--base", "HEAD"]);
        assert!(symbol(&fx, "src/quote.ts#quote").signature.contains(WORDY));
        let mut mcp = Mcp::start(&fx.root);
        mcp.initialize();
        mcp.call("skim_explore", json!({"query": "quote"}));
        write_file(&fx.root, file, &format!("ONLY_ENV_KEY={WORDY}\n"));
        if file == ".env" {
            unshown(&fx, &[WORDY], &mut mcp);
        } else {
            let a = mcp.call("skim_show", json!({"targets": "src/quote.ts"}));
            assert!(!a.to_string().contains(WORDY), "{file}: {a}");
            skim(&fx.root, &["blast", "--base", "HEAD"]);
            unstored(&fx, &[WORDY], file);
        }
        mcp.finish();
        as_fresh(&fx, file);
    }
}

#[test]
fn a_change_of_an_ignored_env_file_takes_effect_at_once() {
    let fx = ignoring(WORDY);
    write_file(
        &fx.root,
        "src/other.ts",
        &format!("export const other = \"{WORDY2}\";\n"),
    );
    let shown = |id: &str, v: &str| {
        indexed(&fx);
        symbol(&fx, id).signature.contains(v)
    };
    let (quote, other) = ("src/quote.ts#quote", "src/other.ts#other");
    assert!(shown(quote, WORDY) && shown(other, WORDY2));
    let step = |what: &str, first: bool, second: bool| {
        assert_eq!(!shown(quote, WORDY), first, "{what}");
        assert_eq!(!shown(other, WORDY2), second, "{what}");
        for (v, hidden) in [(WORDY, first), (WORDY2, second)] {
            if hidden {
                unstored(&fx, &[v], what);
            }
        }
        as_fresh(&fx, what);
    };
    let at = |f: &str| fx.root.join(f);
    write_file(&fx.root, ".env", &format!("A={WORDY}\n"));
    step("added", true, false);
    write_file(&fx.root, ".env", &format!("A={WORDY2}\n"));
    step("edited, of the same size", false, true);
    std::fs::rename(at(".env"), at(".env.local")).unwrap();
    step("renamed", false, true);
    let ignore = std::fs::read_to_string(at(".gitignore")).unwrap();
    write_file(&fx.root, ".gitignore", ".skim/\n");
    step("no longer ignored", false, true);
    write_file(&fx.root, ".gitignore", &ignore);
    step("ignored again", false, true);
    write_file(&fx.root, ".skim-rules.yaml", "exclude: [\"^\\\\.env\"]\n");
    step("excluded", false, false);
    std::fs::remove_file(at(".skim-rules.yaml")).unwrap();
    step("no longer excluded", false, true);
    std::fs::remove_file(at(".env.local")).unwrap();
    step("deleted", false, false);
    // a directory ignored as a whole is not entered, and an example declares nothing
    write_file(&fx.root, "built/.env", &format!("A={WORDY}\n"));
    write_file(&fx.root, ".env.example", &format!("A={WORDY2}\n"));
    step("a build and an example", false, false);
    // tracked though its name is ignored: listed once
    write_file(&fx.root, ".env", &format!("A={WORDY}\n"));
    fx.git(&["add", "-f", ".env"]);
    step("tracked", true, false);
}

#[test]
fn an_ignored_env_file_that_is_not_read_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let fx = ignoring(WORDY);
    write_file(
        &fx.root,
        "src/note.ts",
        "export const note = \"see .env here\";\n",
    );
    let env = fx.root.join(".env");
    let said = |what: &str| {
        for args in [
            &["index"][..],
            &["explore", "quote"],
            &["blast", "--base", "HEAD"],
            &["review"],
        ] {
            let r = skim(&fx.root, args);
            assert!(!r.stderr.contains("skim: "), "{args:?}: {}", r.stderr);
            let said = format!("{}{}", r.stdout, r.stderr);
            assert!(said.contains(what), "{args:?}: {said}");
        }
    };
    // out of the project, also where a text names it
    let outside = fx.root.with_extension("outside");
    std::fs::write(&outside, format!("A={WORDY}\n")).unwrap();
    std::os::unix::fs::symlink(&outside, &env).unwrap();
    said("cannot be read: .env (a link out of the project)");
    assert!(symbol(&fx, "src/quote.ts#quote").signature.contains(WORDY));
    std::fs::remove_file(&env).unwrap();
    std::fs::remove_file(&outside).unwrap();
    // to a file of the project
    write_file(&fx.root, "built/values", &format!("A={WORDY}\n"));
    std::os::unix::fs::symlink(fx.root.join("built/values"), &env).unwrap();
    indexed(&fx);
    unstored(&fx, &[WORDY], "a link inside the project");
    std::fs::remove_file(&env).unwrap();
    let long = format!("A={WORDY}\n{}", "# long\n".repeat(150_000));
    write_file(&fx.root, ".env", &long);
    said("cannot be read: .env (over 1 MB)");
    write_file(&fx.root, ".env", &format!("A={WORDY}\n"));
    indexed(&fx);
    unstored(&fx, &[WORDY], "short again");
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&env).is_err() {
        indexed(&fx);
        unstored(&fx, &[WORDY], "what was concealed stays so");
        // what is stored now, as by blast and review of a revision, cannot know the value
        said("cannot be read: .env;");
    }
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o644)).unwrap();
    indexed(&fx);
    unstored(&fx, &[WORDY], "readable again");
}

/// The watcher of an open mcp takes an edit of an ignored env file without a call.
#[test]
fn a_watching_mcp_conceals_a_new_value_of_an_ignored_env_file() {
    let fx = ignoring(WORDY);
    let mut mcp = Mcp::start_with(&fx.root, &["--watch"]);
    mcp.initialize();
    let a = mcp.call("skim_show", json!({"targets": "src/quote.ts"}));
    assert!(a.to_string().contains(WORDY), "{a}");
    write_file(&fx.root, ".env", &format!("A={WORDY}\n"));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while symbol(&fx, "src/quote.ts#quote").signature.contains(WORDY) {
        assert!(
            std::time::Instant::now() < end,
            "the watcher took no notice"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let a = mcp.call("skim_show", json!({"targets": "src/quote.ts"}));
    assert!(!a.to_string().contains(WORDY), "{a}");
    mcp.finish();
    indexed(&fx);
    unstored(&fx, &[WORDY], "after the watcher");
}

/// Without the ignored env files their values would be stored: a git that cannot list them ends the command, as one
/// that cannot list the files does.
#[test]
fn a_failed_listing_of_ignored_files_stores_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let fx = ignoring(WORDY);
    write_file(&fx.root, ".env", &format!("A={WORDY}\n"));
    let bin = fx.root.with_extension("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = std::env::var("PATH").unwrap();
    std::fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\ncase \"$*\" in *--ignored*) echo 'fatal: made to fail' >&2; exit 128;; esac\nPATH='{path}' exec git \"$@\"\n"
        ),
    )
    .unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(bin.join("git"), mode).unwrap();
    let faulty = format!("{}:{path}", bin.display());
    let r = skim_env(&fx.root, &["index"], &[("PATH", &faulty)]);
    std::fs::remove_dir_all(&bin).unwrap();
    assert!(
        r.code != 0 && r.stderr.contains("made to fail"),
        "{}",
        r.stderr
    );
    unstored(&fx, &[WORDY], "a failed listing");
    indexed(&fx);
    unstored(&fx, &[WORDY], "the next run");
}

/// A comment after a value of an env file does not keep the value from being known, listed or ignored.
#[test]
fn a_value_with_a_comment_in_an_env_file_is_known() {
    let fx = ignoring(WORDY);
    let ignore = std::fs::read_to_string(fx.root.join(".gitignore")).unwrap();
    for listed in [false, true] {
        write_file(
            &fx.root,
            ".gitignore",
            if listed { ".skim/\n" } else { &ignore },
        );
        for line in [
            format!("A={WORDY} # a note"),
            format!("export A=\"{WORDY}\" # a note"),
            format!("A='{WORDY}' # a note"),
            format!("A=\"first\n{WORDY}\" # a note"),
        ] {
            write_file(&fx.root, ".env", "A=1\n");
            indexed(&fx);
            assert!(symbol(&fx, "src/quote.ts#quote").signature.contains(WORDY));
            write_file(&fx.root, ".env", &format!("{line}\nB=2\n"));
            let r = skim(&fx.root, &["show", "src/quote.ts"]);
            assert!(r.code == 0 && !r.stdout.contains(WORDY), "{}", r.stdout);
            unstored(&fx, &[WORDY], &line);
            if listed {
                let r = skim(&fx.root, &["show", ".env"]).stdout;
                assert!(r.contains("A=") || r.contains("A ="), "{r}");
                assert!(!r.contains(WORDY) && !r.contains("a note"), "{r}");
            }
        }
    }
}

/// A text that names a file and quotes a value of it is shown without the value, also when skim does not list the file.
#[test]
fn a_value_beside_the_name_of_an_excluded_env_file_is_not_shown() {
    let fx = ignoring(WORDY);
    write_file(&fx.root, ".skim-rules.yaml", "exclude: [\"^\\\\.env\"]\n");
    let source = |k: &str| format!("export const note = \"{k}\";\n");
    write_file(&fx.root, "src/note.ts", &source("x"));
    write_file(
        &fx.root,
        "src/use.ts",
        "import { note } from \"./note\";\nexport const used = () => note;\n",
    );
    fx.commit_all();
    write_file(&fx.root, ".env", &format!("A={WORDY}\n"));
    write_file(
        &fx.root,
        "src/note.ts",
        &source(&format!(".env:1 has {WORDY}")),
    );
    for args in [&["blast", "--base", "HEAD"][..], &["review"]] {
        let r = skim(&fx.root, args);
        assert!(r.stdout.contains(".env:1 has "), "{args:?}: {}", r.stdout);
        assert!(!r.stdout.contains(WORDY), "{args:?}: {}", r.stdout);
    }
}

/// An env file that stays unreadable is noted once, not by each run.
#[test]
fn an_env_file_that_stays_unreadable_is_not_written_again() {
    use std::os::unix::fs::PermissionsExt;
    let fx = ignoring(WORDY);
    let env = fx.root.join(".env");
    write_file(&fx.root, ".env", &format!("A={WORDY}\n"));
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&env).is_ok() {
        return;
    }
    indexed(&fx);
    std::thread::sleep(std::time::Duration::from_millis(
        skim::index::RACY_MS as u64 + 500,
    ));
    indexed(&fx);
    let state = || {
        ["skim.db", "skim.db-wal"].map(|f| {
            let path = fx.root.join(".skim").join(f);
            let at = std::fs::metadata(&path).ok().map(|m| m.modified().unwrap());
            (at, std::fs::read(&path).ok())
        })
    };
    let before = state();
    indexed(&fx);
    assert!(before == state(), "an idle run wrote to the index");
}

/// No answer that quotes a line of a listed env file shows a value or the comment after it, whole or cut.
#[test]
fn a_comment_in_a_listed_env_file_is_shown_by_no_answer() {
    let fx = project();
    let long = "x".repeat(300);
    for (n, note) in [
        "was hunter2",
        &format!("was {WORDY}"),
        &format!("was hunter2 {long}"),
    ]
    .iter()
    .enumerate()
    {
        write_file(
            &fx.root,
            ".env",
            &format!(
                "KEY_A=shortpw # {note}\nKEY_B=shortpw # {note} too\nKEY_C=\"shortpw\" # {note}\nKEY_D=\"shortpw\"#{note}\n\
                 # KEY_E=shortpw # {note}\nKEY_F= # {note}\nAPI_SECRET=shortpw # {note}\nKEY_G=\"one\nshortpw\" # {note}\n"
            ),
        );
        indexed(&fx);
        let quiet = |out: &str, what: &str| {
            for v in ["shortpw", "was", "hunter2", WORDY] {
                // the query itself is repeated
                if !what.ends_with(v) {
                    assert!(!out.contains(v), "{n} {what} prints {v}: {out}");
                }
            }
        };
        let mut mcp = Mcp::start(&fx.root);
        mcp.initialize();
        for query in ["KEY_", "API_SECRET", "was", "shortpw"] {
            for args in [
                &["discover", query][..],
                &["discover", query, "--in", "all", "--json"],
                &["explore", query],
                &["explore", query, "--json"],
            ] {
                let r = skim(&fx.root, args);
                assert!(r.stdout.contains(".env"), "{args:?}: {}", r.stdout);
                quiet(&r.stdout, &format!("{} {query}", args[0]));
            }
            let a = mcp.call("skim_discover", json!({"query": query, "in": "all"}));
            assert!(a.to_string().contains(".env"), "{a}");
            quiet(&a.to_string(), &format!("skim_discover {query}"));
            let a = mcp.call("skim_explore", json!({"query": query}));
            quiet(&a.to_string(), &format!("skim_explore {query}"));
        }
        mcp.finish();
        quiet(&skim(&fx.root, &["show", ".env"]).stdout, "show .env");
    }
}

/// Lines of a quoted value that begin with # are a part of it, not comments.
#[test]
fn a_line_with_a_hash_inside_an_env_value_is_not_shown() {
    let fx = project();
    for text in [
        "KEY_A=\"aa\n# one\n# hunter2\nbb\"\n",
        "KEY_A='aa\n#one\n  # two\n  # hunter2'\n",
    ] {
        write_file(&fx.root, ".env", text);
        for args in [["show", ".env"], ["explore", ".env"]] {
            let r = skim(&fx.root, &args);
            assert!(r.stdout.contains("KEY_A="), "{args:?}: {}", r.stdout);
            assert!(!r.stdout.contains("hunter2"), "{args:?}: {}", r.stdout);
        }
    }
}

/// The findings an index holds, as JSON lines.
fn findings_of(fx: &Fixture, name: &str) -> String {
    let dir = fx.root.join(".skim");
    let mut dbs = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
    let db = dbs
        .find(|p| {
            let n = p.file_name().unwrap().to_str().unwrap();
            n.starts_with(name) && n.ends_with(".db")
        })
        .unwrap();
    let store = skim::store::open_readonly(db.to_str().unwrap())
        .unwrap()
        .unwrap();
    let all = store.list_findings().unwrap();
    all.iter().map(|f| f.to_js().to_json() + "\n").collect()
}

#[test]
fn two_revisions_with_other_secrets_do_not_pass_them_on() {
    let (old, new) = ("J4bnrtqyvzwkc8Hs2Lf6Xm1", "V9gkdwxhqzptj3Nb5Rc7Yl2");
    for staged in [false, true] {
        for warm in [false, true] {
            let fx = ignoring(WORDY);
            write_file(&fx.root, ".gitignore", ".skim/\n.env\n");
            write_file(
                &fx.root,
                "py/app.py",
                &format!(
                    "from flask import request\n\ndef view(cursor):\n    cursor.execute('{old}' + request.args.get('n') + '{new}')\n"
                ),
            );
            write_file(&fx.root, "py/plain.py", "def plain(x):\n    return x\n");
            write_file(&fx.root, "old/.env", &format!("OLD_KEY='{old}'\n"));
            fx.git(&["add", "-A", "-f", "old/.env"]);
            fx.git(&["add", "-A"]);
            fx.git(&["commit", "-q", "-m", "chore: an env file"]);
            std::fs::remove_file(fx.root.join("old/.env")).unwrap();
            fx.git(&["add", "-A"]);
            write_file(&fx.root, ".env", &format!("NEW_KEY='{new}'\n"));
            skim(&fx.root, &["check"]);
            let alone = findings_of(&fx, "skim.db");
            assert!(alone.contains(old) && !alone.contains(new), "{alone}");
            if !warm {
                std::fs::remove_dir_all(fx.root.join(".skim")).unwrap();
            }
            let args: &[&str] = if staged {
                &["review", "--staged"]
            } else {
                &["review"]
            };
            let out = skim(&fx.root, args);
            assert!(!out.stdout.contains(new), "{}", out.stdout);
            let when = format!("staged {staged}, warm {warm}");
            unstored(&fx, &[new], &when);
            let base = findings_of(&fx, "base-");
            assert!(
                base.contains("taint:") && !base.contains(old),
                "{when}: {base}"
            );
            for e in std::fs::read_dir(fx.root.join(".skim")).unwrap() {
                let p = e.unwrap().path();
                if p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("base-")
                {
                    let bytes = std::fs::read(&p).unwrap();
                    assert!(!String::from_utf8_lossy(&bytes).contains(old), "{when}");
                }
            }
            skim(&fx.root, &["check"]);
            assert_eq!(findings_of(&fx, "skim.db"), alone, "{when}");
        }
    }
}

/// A secret inside a value of an env file is known by itself: in every answer, the index and a revision index.
#[test]
fn a_secret_inside_an_env_value_is_neither_stored_nor_shown() {
    const ENCODED: &str = "Q7wzxkvjqp%40gt4Rm8Wd3Kz5";
    const DECODED: &str = "Q7wzxkvjqp@gt4Rm8Wd3Kz5";
    for (n, (line, part)) in [
        (format!("A=postgres://user:{WORDY}@db:5432/app"), WORDY),
        (format!("A=redis://:{WORDY}@cache:6379 # a note"), WORDY),
        (format!("A=postgres://user:{ENCODED}@db/app"), DECODED),
        (format!("A=postgres://user:{ENCODED}@db/app"), ENCODED),
        (format!("A=https://{WORDY}@git.example.com/x"), WORDY),
        (
            format!("A=jdbc:postgresql://db/app?user=a&password={WORDY}"),
            WORDY,
        ),
        (format!("A=\"{{\\\"password\\\":\\\"{WORDY}\\\"}}\""), WORDY),
        (
            format!("A='{{\n\"url\": \"https://u:{WORDY}@h/x\"\n}}'"),
            WORDY,
        ),
        (format!("A=1 # was postgres://user:{WORDY}@db/app"), WORDY),
        (format!("# A=postgres://user:{WORDY}@db/app"), WORDY),
    ]
    .into_iter()
    .enumerate()
    {
        let fx = ignoring(part);
        if n % 2 == 1 {
            write_file(&fx.root, ".gitignore", ".skim/\n");
        }
        // without the env file the index and that of the revision hold it
        skim(&fx.root, &["blast", "--base", "HEAD"]);
        assert!(
            symbol(&fx, "src/quote.ts#quote").signature.contains(part),
            "{line}"
        );
        write_file(&fx.root, ".env", &format!("{line}\n"));
        // the same in a second file
        write_file(&fx.root, ".env.local", &format!("{line}\n"));
        let mut mcp = Mcp::start(&fx.root);
        mcp.initialize();
        for args in [
            &["show", "src/quote.ts"][..],
            &["explore", "quote"],
            &["discover", "quote", "--in", "all", "--json"],
            &["blast", "--base", "HEAD"],
        ] {
            let r = skim(&fx.root, args);
            assert!(
                r.code == 0 && !r.stdout.is_empty(),
                "{line} {args:?} gives no answer: exit {}, stdout {:?}, stderr {}",
                r.code,
                r.stdout,
                r.stderr
            );
            assert!(
                !r.stdout.contains(part),
                "{line} {args:?} prints {part}: {}",
                r.stdout
            );
        }
        for (tool, args) in [
            ("skim_show", json!({"targets": "src/quote.ts"})),
            ("skim_explore", json!({"query": "quote"})),
            ("skim_discover", json!({"query": "quote", "in": "all"})),
        ] {
            let a = mcp.call(tool, args);
            assert!(!Mcp::is_error(&a), "{line} {tool} gives no answer: {a}");
            assert!(
                !a.to_string().contains(part),
                "{line} {tool} prints {part}: {a}"
            );
        }
        mcp.finish();
        indexed(&fx);
        unstored(&fx, &[part], &line);
        as_fresh(&fx, &line);
    }
}

/// secrets.allow lets a part through alone; where it matches the whole value, that and its parts.
#[test]
fn an_allowed_env_value_shows_its_parts_and_an_allowed_part_only_itself() {
    let fx = project();
    let whole = format!("postgres://user:{WORDY}@db/app");
    write_file(
        &fx.root,
        ".env",
        &format!("A={whole}\nB=redis://:{WORDY2}@cache\n"),
    );
    write_file(
        &fx.root,
        "src/parts.ts",
        &format!(
            "export const one = \"{WORDY}\";\nexport const all = \"{whole}\";\nexport const other = \"{WORDY2}\";\n"
        ),
    );
    for (allow, part, all) in [
        (format!("^{WORDY}$"), true, false),
        ("^postgres://".to_string(), true, true),
        ("^none$".to_string(), false, false),
    ] {
        write_file(
            &fx.root,
            ".skim-rules.yaml",
            &format!("secrets:\n  allow: [\"{allow}\"]\n"),
        );
        let r = skim(&fx.root, &["show", "src/parts.ts"]);
        assert!(r.stdout.contains("const other"), "{allow}: {}", r.stderr);
        let shown = |v: &str| r.stdout.contains(&format!("\"{v}\""));
        assert_eq!(
            (shown(WORDY), shown(&whole), shown(WORDY2)),
            (part, all, false),
            "{allow}: {}",
            r.stdout
        );
    }
}

/// Hosts, ports, user names, words and other harmless parts of an env value stay in the source, and so does a part
/// that is the name of a symbol.
#[test]
fn harmless_parts_of_an_env_value_stay_visible() {
    let fx = project();
    let host = "db-primary.eu-west-1.rds.amazonaws.com";
    write_file(
        &fx.root,
        ".env",
        &format!(
            "A=postgres://app_user_2024_readonly:postgres@{host}:5432/app_production\nB=https://u:{WORDY}@h/x\n\
             C={{\"image\":\"team/app:2026.12.29-a1b2c3d4\"}}\nD=claude-opus-4-20250514,gpt-4o-mini-2024-07-18\n"
        ),
    );
    let parts = [
        "app_user_2024_readonly",
        host,
        "app_production",
        "team/app:2026.12.29-a1b2c3d4",
        "claude-opus-4-20250514",
        WORDY,
    ];
    let mut source = format!("export const {WORDY} = 1;\n");
    for (i, p) in parts.iter().enumerate() {
        source += &format!("export const part{i} = \"{p}\";\n");
    }
    write_file(&fx.root, "src/parts.ts", &source);
    let r = skim(&fx.root, &["show", "src/parts.ts"]);
    for p in parts {
        assert!(r.stdout.contains(&format!("\"{p}\"")), "{p}: {}", r.stdout);
    }
}
