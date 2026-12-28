//! Opt-in embeddings through the binary, against loopback mocks only. Nothing is sent or stored without
//! skim embed or discover --embed naming a provider, whatever the environment, System-1 consent or MCP do; the mock
//! embeds by concept (synonyms share a dimension), so discover --embed finds by meaning what the text ranking misses.
//! Changed text and another model invalidate vectors, which then fall back to text; malformed, failed and redirected
//! replies store nothing wrong; caps bound every request; an embed in flight blocks no other command.

mod support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{CANARY, Mcp, server, skim_env};

const SECRET: &str = "AKIAIOSFODNN7EXAMPLE";

/// retry, payment, user, logging; the last dimension keeps a vector from being all zero.
const CONCEPTS: &[&[&str]] = &[
    &["retry", "resubmit", "again", "backoff"],
    &["payment", "charge", "billing", "invoice", "card"],
    &["user", "account", "login"],
    &["log", "print", "debug"],
];

fn concept_vector(text: &str) -> Vec<f64> {
    let lower = text.to_lowercase();
    let mut v: Vec<f64> = CONCEPTS
        .iter()
        .map(|g| g.iter().map(|w| lower.matches(w).count()).sum::<usize>() as f64)
        .collect();
    v.push(0.1);
    v
}

fn inputs(body: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(body).unwrap();
    v["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

/// The ollama wire: {"embeddings": [...]} in input order.
fn ollama(body: &str) -> (u16, String) {
    let e: Vec<Vec<f64>> = inputs(body).iter().map(|t| concept_vector(t)).collect();
    (200, json!({"embeddings": e, "model": "m"}).to_string())
}

/// The OpenAI wire, in reverse order: the index places each vector.
fn openai(body: &str) -> (u16, String) {
    let data: Vec<Value> = inputs(body)
        .iter()
        .enumerate()
        .rev()
        .map(|(i, t)| json!({"object": "embedding", "index": i, "embedding": concept_vector(t)}))
        .collect();
    (
        200,
        json!({"object": "list", "data": data, "model": "text-embedding-3-small"}).to_string(),
    )
}

fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const BILLING: &str = "/** Try the card again, with backoff. */\nexport function resubmitCharge(card: string) {\n  return card.length;\n}\n";

fn repo(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    write(&root, "package.json", "{\"name\":\"p\"}\n");
    write(&root, "src/billing.ts", BILLING);
    write(
        &root,
        "src/users.ts",
        "/** Signs an account in. */\nexport function loginUser(name: string) {\n  return name;\n}\n",
    );
    write(
        &root,
        "src/logs.ts",
        "/** Prints a debug line. */\nexport function debugPrint(line: string) {\n  console.log(line);\n}\n",
    );
    write(
        &root,
        "src/keys.ts",
        &format!("export function awsKey() {{\n  return \"{SECRET}\";\n}}\n"),
    );
    root
}

fn env(url: &str) -> Vec<(&'static str, String)> {
    vec![
        ("SKIM_EMBED_ENDPOINT", url.to_string()),
        ("SKIM_EMBED_MODEL", "m".to_string()),
    ]
}

fn run(root: &Path, args: &[&str], env: &[(&'static str, String)]) -> support::Run {
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    skim_env(root, args, &env)
}

fn json_of(r: &support::Run) -> Value {
    serde_json::from_str(&r.stdout).unwrap_or_else(|_| panic!("{} {}", r.stdout, r.stderr))
}

fn symbols(v: &Value) -> Vec<String> {
    v["data"]["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["target"].as_str().unwrap().to_string())
        .collect()
}

fn caveats(v: &Value) -> String {
    v["caveats"].to_string()
}

fn vectors(root: &Path) -> Vec<(String, usize)> {
    let db = rusqlite::Connection::open(root.join(".skim/vectors.db")).unwrap();
    let mut st = db
        .prepare("SELECT id, length(vec) FROM vectors ORDER BY id")
        .unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn read_only(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        root.join(".skim/vectors.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn meta(root: &Path, key: &str) -> Option<String> {
    read_only(root)
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .ok()
}

fn next(root: &Path) -> i64 {
    read_only(root)
        .query_row("SELECT count(*) FROM next", [], |r| r.get(0))
        .unwrap()
}

/// The name and bytes of every file of vectors.db (the database, its journal and shared memory).
fn vector_files(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(root.join(".skim"))
        .unwrap()
        .map(|d| d.unwrap())
        .filter(|d| d.file_name().to_string_lossy().starts_with("vectors.db"))
        .map(|d| {
            (
                d.file_name().to_string_lossy().into_owned(),
                std::fs::read(d.path()).unwrap_or_default(),
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn nothing_is_sent_or_stored_without_embed_and_no_other_consent_enables_it() {
    let root = repo("emb-default");
    let mock = server(ollama);
    let s1 = server(|_| (500, "{}".into()));
    let mut e = env(&mock.url);
    e.extend([
        ("SKIM_SYSTEM1_ENDPOINT", s1.url.clone()),
        ("SKIM_SYSTEM1_MODEL", "m1".to_string()),
        ("OPENAI_API_KEY", "k-openai".to_string()),
    ]);
    for args in [
        &["index"][..],
        &["check", "--json"],
        &["blast", "--json"],
        &["discover", "retry payment", "--json"],
        &["explore", "retry payment", "--json"],
        &["check", "--system1", "jev", "--json"],
        &[
            "ask",
            "src/billing.ts:resubmitCharge",
            "--system1",
            "jev",
            "--questions",
            r#"[{"name":"real","predicate":"is it?"}]"#,
        ],
    ] {
        let r = run(&root, args, &e);
        assert!(r.code != 2, "{args:?}: {}", r.stderr);
    }
    // a discover --embed without vectors falls back and sends nothing either
    let r = run(
        &root,
        &["discover", "retry payment", "--embed", "ollama", "--json"],
        &e,
    );
    assert_eq!(r.code, 1, "{}", r.stderr);
    let v = json_of(&r);
    assert!(
        caveats(&v).contains("no vectors yet: run skim embed ollama"),
        "{v}"
    );
    assert_eq!(v["data"]["semantic"]["requests"], 0);
    let mut m = Mcp::start_env(
        &root,
        &[],
        &[
            ("SKIM_EMBED_ENDPOINT", &mock.url),
            ("SKIM_EMBED_MODEL", "m"),
        ],
    );
    m.initialize();
    let tools = m.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 10);
    assert!(!tools.to_string().contains("embed"), "{tools}");
    let found = m.call("skim_explore", json!({"query": "retry payment"}));
    assert!(found["result"].is_object(), "{found}");
    drop(m);
    assert_eq!(
        mock.count(),
        0,
        "an embedding request was sent without consent"
    );
    assert!(!root.join(".skim/vectors.db").exists());
}

#[test]
fn embed_keeps_int8_vectors_of_redacted_text_and_discover_finds_by_meaning() {
    let root = repo("emb-meaning");
    let mock = server(ollama);
    let e = env(&mock.url);
    let plain = json_of(&run(&root, &["discover", "retry payment", "--json"], &e));
    assert!(
        !symbols(&plain).iter().any(|s| s.contains("resubmitCharge")),
        "{plain}"
    );

    let r = run(&root, &["embed", "ollama", "--json"], &e);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v = json_of(&r);
    assert_eq!(
        (
            v["data"]["symbols"].clone(),
            v["data"]["embedded"].clone(),
            v["data"]["requests"].clone(),
            v["data"]["dims"].clone()
        ),
        (json!(4), json!(4), json!(1), json!(5)),
        "{v}"
    );
    assert_eq!(mock.count(), 1);
    let head = &mock.heads()[0];
    assert!(head.starts_with("post /api/embed "), "{head}");
    assert!(!head.contains("authorization"), "{head}");
    let sent = mock.bodies()[0].to_string();
    assert!(!sent.contains(SECRET), "a secret was sent: {sent}");
    assert!(
        sent.contains("resubmitCharge") && sent.contains("Try the card again"),
        "{sent}"
    );
    // one int8 byte per dimension
    let stored = vectors(&root);
    assert_eq!(stored.len(), 4);
    assert!(stored.iter().all(|(_, len)| *len == 5), "{stored:?}");

    let r = run(
        &root,
        &["discover", "retry payment", "--embed", "ollama", "--json"],
        &e,
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v = json_of(&r);
    assert_eq!(symbols(&v)[0], "src/billing.ts:resubmitCharge", "{v}");
    assert_eq!(v["data"]["semantic"]["ranking"], "hybrid");
    assert_eq!(
        v["data"]["route"],
        json!({"class": "natural", "strategy": "semantic"})
    );
    assert_eq!(v["data"]["semantic"]["missing"], 0);
    assert_eq!(mock.count(), 2);
    assert_eq!(inputs(&mock.bodies()[1].to_string()), ["retry payment"]);
    // vectors outside --scope are not used
    let v = json_of(&run(
        &root,
        &[
            "discover",
            "logging",
            "--embed",
            "ollama",
            "--scope",
            "src/billing.ts",
            "--json",
        ],
        &e,
    ));
    assert!(
        symbols(&v).iter().all(|s| s.starts_with("src/billing.ts:")),
        "{v}"
    );
    // a query holding a secret is not sent
    let r = run(
        &root,
        &["discover", SECRET, "--embed", "ollama", "--json"],
        &e,
    );
    assert!(
        caveats(&json_of(&r)).contains("holds a secret value: nothing was sent"),
        "{}",
        r.stdout
    );
    // nothing changed: nothing is sent again
    let v = json_of(&run(&root, &["embed", "ollama", "--json"], &e));
    assert_eq!(
        (v["data"]["upToDate"].clone(), v["data"]["requests"].clone()),
        (json!(4), json!(0)),
        "{v}"
    );
    // the scoped query was the third request; the secret query and this run sent none
    assert_eq!(mock.count(), 3);
}

#[test]
fn the_openai_wire_keeps_its_key_to_its_own_host_and_places_vectors_by_index() {
    let root = repo("emb-openai");
    let mock = server(openai);
    let mut e = vec![
        ("SKIM_EMBED_ENDPOINT", mock.url.clone()),
        ("OPENAI_API_KEY", "k-openai".to_string()),
    ];
    let r = run(&root, &["embed", "openai", "--json"], &e);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        !mock.heads()[0].contains("k-openai"),
        "OpenAI's key went to another host"
    );
    e.push(("SKIM_EMBED_API_KEY", "k-proxy".to_string()));
    let v = json_of(&run(
        &root,
        &["discover", "retry payment", "--embed", "openai", "--json"],
        &e,
    ));
    let head = mock.heads().pop().unwrap();
    assert!(
        head.starts_with("post /v1/embeddings ") && head.contains("authorization: bearer k-proxy"),
        "{head}"
    );
    assert_eq!(mock.bodies()[0]["encoding_format"], "float");
    assert_eq!(symbols(&v)[0], "src/billing.ts:resubmitCharge", "{v}");
    // remote endpoints need https and a key; nothing is sent then
    let before = mock.count();
    for (endpoint, key) in [("http://embed.example", "k"), ("https://embed.example", "")] {
        let e = vec![
            ("SKIM_EMBED_ENDPOINT", endpoint.to_string()),
            ("SKIM_EMBED_API_KEY", key.to_string()),
        ];
        assert_eq!(run(&root, &["embed", "openai"], &e).code, 2, "{endpoint}");
    }
    assert_eq!(mock.count(), before);
}

#[test]
fn changed_text_and_another_model_invalidate_vectors_which_fall_back_to_text() {
    let root = repo("emb-stale");
    let mock = server(ollama);
    let e = env(&mock.url);
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 0);
    // a new line above shifts every symbol of the file but changes none: nothing is embedded again
    write(
        &root,
        "src/users.ts",
        &format!(
            "\n{}",
            std::fs::read_to_string(root.join("src/users.ts")).unwrap()
        ),
    );
    // a changed body is stale until embedded again, and ranks by text and call graph meanwhile
    write(
        &root,
        "src/billing.ts",
        &BILLING.replace("card.length", "card.length + 1"),
    );
    let v = json_of(&run(
        &root,
        &["discover", "retry payment", "--embed", "ollama", "--json"],
        &e,
    ));
    assert_eq!(v["data"]["semantic"]["missing"], 2, "{v}");
    assert!(
        caveats(&v).contains("2 of 4 symbols under scope have no current vector"),
        "{v}"
    );
    assert!(
        !symbols(&v).iter().any(|s| s.contains("resubmitCharge")),
        "a stale vector was used: {v}"
    );
    let before = mock.count();
    let v = json_of(&run(&root, &["embed", "ollama", "--json"], &e));
    assert_eq!(
        (
            v["data"]["embedded"].clone(),
            v["data"]["refreshed"].clone()
        ),
        (json!(1), json!(1)),
        "{v}"
    );
    assert_eq!(inputs(&mock.bodies()[before].to_string()).len(), 1);
    assert!(inputs(&mock.bodies()[before].to_string())[0].contains("card.length + 1"));
    let v = json_of(&run(
        &root,
        &["discover", "retry payment", "--embed", "ollama", "--json"],
        &e,
    ));
    assert_eq!(symbols(&v)[0], "src/billing.ts:resubmitCharge", "{v}");
    // a removed symbol's vector goes with it
    std::fs::remove_file(root.join("src/logs.ts")).unwrap();
    let v = json_of(&run(&root, &["embed", "ollama", "--json"], &e));
    assert_eq!(v["data"]["removed"], 1, "{v}");
    // another model: the vectors are not used, then embedded again whole
    let mut other = env(&mock.url);
    other[1].1 = "m2".into();
    let before = mock.count();
    let v = json_of(&run(
        &root,
        &["discover", "retry payment", "--embed", "ollama", "--json"],
        &other,
    ));
    assert!(
        caveats(&v).contains("the vectors are of ollama:m, not ollama:m2"),
        "{v}"
    );
    assert_eq!(mock.count(), before);
    let v = json_of(&run(&root, &["embed", "ollama", "--json"], &other));
    assert_eq!(v["data"]["embedded"], 3, "{v}");
    // a vectors.db that is not ours is refused, not overwritten
    std::fs::remove_file(root.join(".skim/vectors.db")).unwrap();
    let other_db = rusqlite::Connection::open(root.join(".skim/vectors.db")).unwrap();
    other_db
        .execute_batch("CREATE TABLE vectors (x); INSERT INTO vectors VALUES (1);")
        .unwrap();
    drop(other_db);
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 1);
    let kept: i64 = rusqlite::Connection::open(root.join(".skim/vectors.db"))
        .unwrap()
        .query_row("SELECT x FROM vectors", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 1);
    std::fs::write(root.join(".skim/vectors.db"), "not sqlite").unwrap();
    let r = run(&root, &["embed", "ollama"], &e);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("move it away"), "{}", r.stderr);
    assert_eq!(
        std::fs::read(root.join(".skim/vectors.db")).unwrap(),
        b"not sqlite"
    );
    let v = json_of(&run(
        &root,
        &["discover", "retry payment", "--embed", "ollama", "--json"],
        &e,
    ));
    assert_eq!(v["data"]["semantic"]["ranking"], "text", "{v}");
    // the route says the meaning was not used, and why
    assert_eq!(v["data"]["route"]["strategy"], "semantic");
    assert_eq!(v["data"]["route"]["fallback"], v["caveats"][0], "{v}");
}

#[test]
fn a_dry_run_only_reads_and_another_model_replaces_the_vectors_in_use_only_when_complete() {
    let root = repo("emb-switch");
    let mock = server(ollama);
    let e = env(&mock.url);
    let mut b = env(&mock.url);
    b[1].1 = "m2".into();
    // no vectors.db: a dry run creates none and sends nothing
    let v = json_of(&run(&root, &["embed", "ollama", "--dry-run", "--json"], &b));
    assert_eq!(v["data"]["plannedRequests"], 1, "{v}");
    assert!(vector_files(&root).is_empty());
    assert_eq!(mock.count(), 0);
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 0);
    let a = vector_files(&root);
    let query = ["discover", "retry payment", "--embed", "ollama", "--json"];
    let found = symbols(&json_of(&run(&root, &query, &e)));
    assert_eq!(found[0], "src/billing.ts:resubmitCharge");
    let sent = mock.count();
    // dry runs of another model, and of this one with a moved and a changed symbol, write nothing
    write(
        &root,
        "src/users.ts",
        &format!(
            "\n{}",
            std::fs::read_to_string(root.join("src/users.ts")).unwrap()
        ),
    );
    write(
        &root,
        "src/logs.ts",
        "/** Prints a debug line. */\nexport function debugPrint(line: string) {\n  console.info(line);\n}\n",
    );
    for (env, want) in [(&b, json!([4, 0, 1])), (&e, json!([1, 1, 1]))] {
        let v = json_of(&run(
            &root,
            &["embed", "ollama", "--dry-run", "--json"],
            env,
        ));
        let got = json!([
            v["data"]["symbols"].as_u64().unwrap() - v["data"]["upToDate"].as_u64().unwrap(),
            v["data"]["refreshed"],
            v["data"]["plannedRequests"]
        ]);
        assert_eq!(got, want, "{v}");
        assert_eq!(v["data"]["inUse"], "ollama:m", "{v}");
        assert!(caveats(&v).contains("nothing was sent or stored"), "{v}");
        assert_eq!(vector_files(&root), a);
    }
    let v = json_of(&run(&root, &query, &e));
    assert_eq!(v["data"]["semantic"]["missing"], 2, "{v}");
    assert_eq!(vector_files(&root), a);
    assert_eq!(mock.count(), sent + 1);
    let sent = mock.count();
    write(
        &root,
        "src/logs.ts",
        "/** Prints a debug line. */\nexport function debugPrint(line: string) {\n  console.log(line);\n}\n",
    );
    // the text is back: the run only moves the shifted symbol and sends nothing
    let v = json_of(&run(&root, &["embed", "ollama", "--json"], &e));
    assert_eq!(
        (
            v["data"]["refreshed"].clone(),
            v["data"]["requests"].clone()
        ),
        (json!(1), json!(0)),
        "{v}"
    );
    assert_eq!(mock.count(), sent);
    let a = vector_files(&root);
    // a switch that fails keeps the vectors in use, which still rank
    let down = server(|_| (500, "{}".into()));
    let mut failing = env(&down.url);
    failing[1].1 = "m2".into();
    let r = run(&root, &["embed", "ollama"], &failing);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("the vectors of ollama:m stay in use"),
        "{}",
        r.stderr
    );
    assert_eq!(
        (meta(&root, "model"), vectors(&root).len()),
        (Some("ollama:m".into()), 4)
    );
    let v = json_of(&run(&root, &query, &e));
    assert_eq!(
        (symbols(&v), &v["data"]["semantic"]["ranking"]),
        (found.clone(), &json!("hybrid")),
        "{v}"
    );
    let v = json_of(&run(&root, &query, &b));
    assert!(
        caveats(&v).contains("the vectors are of ollama:m, not ollama:m2"),
        "{v}"
    );
    // a complete switch replaces them in one commit
    let v = json_of(&run(&root, &["embed", "ollama", "--json"], &b));
    assert_eq!(
        (v["data"]["embedded"].clone(), v["data"]["inUse"].clone()),
        (json!(4), json!("ollama:m2")),
        "{v}"
    );
    assert!(
        caveats(&v).contains("the vectors of ollama:m2 replaced those of ollama:m"),
        "{v}"
    );
    assert_eq!(
        (
            meta(&root, "model"),
            meta(&root, "next_model"),
            next(&root),
            vectors(&root).len()
        ),
        (Some("ollama:m2".into()), None, 0, 4)
    );
    let v = json_of(&run(&root, &query, &b));
    assert_eq!(
        (symbols(&v)[0].as_str(), &v["data"]["semantic"]["ranking"]),
        ("src/billing.ts:resubmitCharge", &json!("hybrid")),
        "{v}"
    );
    assert_ne!(vector_files(&root), a);
}

#[test]
fn a_competing_change_of_the_set_stops_an_embed_and_no_link_is_written_through() {
    let root = repo("emb-race");
    many(&root);
    let mock = server(ollama);
    let e = env(&mock.url);
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 0);
    // between the two batches of another model, a competing run changes the next set's dimensions or model
    for (key, value) in [("next_model", "ollama:m3"), ("next_dims", "7")] {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let db = root.join(".skim/vectors.db");
        let race = server(move |body| {
            if seen.fetch_add(1, Ordering::SeqCst) == 1 {
                let c = rusqlite::Connection::open(&db).unwrap();
                c.busy_timeout(Duration::from_secs(10)).unwrap();
                c.execute("UPDATE meta SET value = ?2 WHERE key = ?1", [key, value])
                    .unwrap();
            }
            ollama(body)
        });
        let mut b = env(&race.url);
        b[1].1 = "m2".into();
        let r = run(&root, &["embed", "ollama"], &b);
        assert_eq!(r.code, 1, "{key}: {}", r.stdout);
        assert!(
            r.stderr.contains("changed vectors.db meanwhile: 64 of 74 symbols were stored; the vectors of ollama:m stay in use"),
            "{key}: {}",
            r.stderr
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            (
                meta(&root, "model"),
                meta(&root, "dims"),
                vectors(&root).len()
            ),
            (Some("ollama:m".into()), Some("5".into()), 74),
            "{key}"
        );
    }
    // vectors.db or its journal as a link: nothing is written where it points
    let outside = TmpDir::canonical("emb-outside");
    let kept = outside.join("vectors.db");
    std::fs::copy(root.join(".skim/vectors.db"), &kept).unwrap();
    let before = std::fs::read(&kept).unwrap();
    let mut b = env(&mock.url);
    b[1].1 = "m2".into();
    let sent = mock.count();
    std::fs::remove_file(root.join(".skim/vectors.db")).unwrap();
    std::os::unix::fs::symlink(&kept, root.join(".skim/vectors.db")).unwrap();
    for args in [&["embed", "ollama"][..], &["embed", "ollama", "--dry-run"]] {
        for env in [&e, &b] {
            assert_eq!(run(&root, args, env).code, 1, "{args:?}");
        }
    }
    assert_eq!(std::fs::read(&kept).unwrap(), before);
    std::fs::remove_file(root.join(".skim/vectors.db")).unwrap();
    std::fs::copy(&kept, root.join(".skim/vectors.db")).unwrap();
    let journal = outside.join("journal");
    std::fs::write(&journal, b"").unwrap();
    std::os::unix::fs::symlink(&journal, root.join(".skim/vectors.db-journal")).unwrap();
    // a model never seen resets the next set first, which writes the journal before any request
    b[1].1 = "m4".into();
    let r = run(&root, &["embed", "ollama"], &b);
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stderr.contains("vectors.db"), "{}", r.stderr);
    assert_eq!(std::fs::read(&journal).unwrap(), b"");
    assert_eq!(std::fs::read(&kept).unwrap(), before);
    assert_eq!(mock.count(), sent);
}

#[test]
fn only_the_exact_current_layout_is_used_and_any_other_file_is_refused_unchanged() {
    let current = "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
        CREATE TABLE vectors (id TEXT PRIMARY KEY, file TEXT NOT NULL, file_hash TEXT NOT NULL,
          fingerprint TEXT NOT NULL, vec BLOB NOT NULL) STRICT, WITHOUT ROWID;";
    let layouts = [
        // the version without the table of the next set: an incomplete layout
        ("incomplete", format!("{current} PRAGMA user_version = 1;")),
        // the version on a foreign file
        (
            "foreign",
            "CREATE TABLE notes (body TEXT); PRAGMA user_version = 1;".to_string(),
        ),
        // the current tables under another version
        (
            "other-version",
            format!("{current} CREATE TABLE next (id TEXT); PRAGMA user_version = 2;"),
        ),
    ];
    let root = repo("emb-layout");
    let mock = server(ollama);
    let e = env(&mock.url);
    for (label, ddl) in layouts {
        std::fs::create_dir_all(root.join(".skim")).unwrap();
        let _ = std::fs::remove_file(root.join(".skim/vectors.db"));
        rusqlite::Connection::open(root.join(".skim/vectors.db"))
            .unwrap()
            .execute_batch(&ddl)
            .unwrap();
        let before = vector_files(&root);
        for args in [
            &["embed", "ollama"][..],
            &["embed", "ollama", "--dry-run"],
            &["discover", "retry payment", "--embed", "ollama"],
        ] {
            let r = run(&root, args, &e);
            let said = format!("{}{}", r.stderr, r.stdout);
            assert!(
                said.contains(
                    "not a current skim vectors database: remove it, then run skim embed again"
                ),
                "{label} {args:?}: {said}"
            );
            assert_eq!(vector_files(&root), before, "{label} {args:?}");
        }
        assert_eq!(mock.count(), 0, "{label}");
    }
    // a new database is made at user_version 1 with the layout it is then trusted by
    let _ = std::fs::remove_file(root.join(".skim/vectors.db"));
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 0);
    let version: i64 = read_only(&root)
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1);
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 0);
    assert_eq!(vectors(&root).len(), 4);
}

fn many(root: &Path) {
    let body: String = (0..70)
        .map(|i| format!("export function chargeStep{i}() {{\n  return {i};\n}}\n"))
        .collect();
    write(root, "src/many.ts", &body);
}

#[test]
fn bad_replies_store_nothing_wrong_and_an_interrupted_embed_resumes() {
    let root = repo("emb-bad");
    many(&root);
    for (status, reply, why) in [
        (
            200,
            format!(r#"{{"embeddings": [[1, "{CANARY}"]]}}"#),
            "returned an invalid reply",
        ),
        (
            200,
            r#"{"embeddings": [[1, 2]]}"#.to_string(),
            "1 vectors for 64 inputs",
        ),
        (
            200,
            "{\"embeddings\": [".to_string() + &vec!["[NaN]"; 64].join(",") + "]}",
            "not JSON",
        ),
        (503, CANARY.to_string(), "answered 503 ("),
    ] {
        let mock = server(move |_| (status, reply.clone()));
        let r = run(&root, &["embed", "ollama"], &env(&mock.url));
        assert_eq!(r.code, 1, "{}", r.stdout);
        assert!(r.stderr.contains(why), "{}", r.stderr);
        assert!(
            !r.stderr.contains(CANARY) && !r.stdout.contains(CANARY),
            "{}",
            r.stderr
        );
        assert!(vectors(&root).is_empty());
    }
    // a redirect is not followed: its target never hears of the request
    let target = server(ollama);
    let loc = format!("location: {}/api/embed", target.url);
    let redirect = server(move |_| (307, loc.clone()));
    let r = run(&root, &["embed", "ollama"], &env(&redirect.url));
    assert!(r.stderr.contains("answered 307"), "{}", r.stderr);
    assert_eq!(target.count(), 0);
    // the second batch fails: the first stays, and the next run sends only the rest
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let flaky = server(move |b| {
        if seen.fetch_add(1, Ordering::SeqCst) == 1 {
            (500, "{}".into())
        } else {
            ollama(b)
        }
    });
    let r = run(&root, &["embed", "ollama"], &env(&flaky.url));
    assert_eq!(r.code, 1);
    assert!(
        r.stderr
            .contains("64 of 74 symbols were stored; run skim embed again"),
        "{}",
        r.stderr
    );
    assert_eq!(vectors(&root).len(), 64);
    let mock = server(ollama);
    let v = json_of(&run(&root, &["embed", "ollama", "--json"], &env(&mock.url)));
    assert_eq!(
        (v["data"]["embedded"].clone(), v["data"]["upToDate"].clone()),
        (json!(10), json!(64)),
        "{v}"
    );
    assert_eq!(inputs(&mock.bodies()[0].to_string()).len(), 10);
    // a failing query request falls back to text
    let down = server(|_| (500, "{}".into()));
    let r = run(
        &root,
        &["discover", "retry payment", "--embed", "ollama", "--json"],
        &env(&down.url),
    );
    let v = json_of(&r);
    assert_eq!(v["data"]["semantic"]["ranking"], "text", "{v}");
    assert!(caveats(&v).contains("answered 500"), "{v}");
}

#[test]
fn caps_and_dry_runs_bound_what_is_sent_and_usage_errors_send_nothing() {
    let root = repo("emb-caps");
    many(&root);
    let mock = server(ollama);
    let e = env(&mock.url);
    let v = json_of(&run(&root, &["embed", "ollama", "--dry-run", "--json"], &e));
    assert_eq!(
        (
            v["data"]["plannedRequests"].clone(),
            v["data"]["requests"].clone()
        ),
        (json!(2), json!(0)),
        "{v}"
    );
    assert_eq!(mock.count(), 0);
    let v = json_of(&run(
        &root,
        &["embed", "ollama", "--max-tokens", "5", "--json"],
        &e,
    ));
    assert_eq!(
        (
            v["data"]["requests"].clone(),
            v["data"]["remaining"].clone()
        ),
        (json!(0), json!(74)),
        "{v}"
    );
    let v = json_of(&run(
        &root,
        &["embed", "ollama", "--max-requests", "1", "--json"],
        &e,
    ));
    assert_eq!(
        (
            v["data"]["embedded"].clone(),
            v["data"]["remaining"].clone(),
            v["data"]["complete"].clone()
        ),
        (json!(64), json!(10), json!(false)),
        "{v}"
    );
    assert!(
        caveats(&v).contains("10 symbol(s) left over --max-requests 1"),
        "{v}"
    );
    assert_eq!(mock.count(), 1);
    let v = json_of(&run(
        &root,
        &[
            "discover",
            "retry",
            "--embed",
            "ollama",
            "--max-tokens",
            "1",
            "--json",
        ],
        &e,
    ));
    assert!(
        caveats(&v).contains("exceed --max-tokens 1: nothing was sent"),
        "{v}"
    );
    // a dry run of discover sends nothing even with vectors
    let v = json_of(&run(
        &root,
        &[
            "discover",
            "retry",
            "--embed",
            "ollama",
            "--dry-run",
            "--json",
        ],
        &e,
    ));
    assert!(caveats(&v).contains("dry run: nothing was sent"), "{v}");
    assert_eq!(mock.count(), 1);
    // another model fills its own set: the old model's vectors stay in use until it holds every symbol
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 0);
    assert_eq!(vectors(&root).len(), 74);
    let mut other = env(&mock.url);
    other[1].1 = "m2".into();
    assert_eq!(
        run(&root, &["embed", "ollama", "--max-requests", "1"], &other).code,
        0
    );
    assert_eq!(
        (vectors(&root).len(), meta(&root, "model"), next(&root)),
        (74, Some("ollama:m".into()), 64)
    );
    assert_eq!(run(&root, &["embed", "ollama"], &other).code, 0);
    assert_eq!(
        (vectors(&root).len(), meta(&root, "model"), next(&root)),
        (74, Some("ollama:m2".into()), 0)
    );
    let before = mock.count();
    for args in [
        &["embed"][..],
        &["embed", "jev"],
        &["embed", "ollama", "openai"],
        &["discover", "x", "--max-tokens", "5"],
        &["discover", "x", "--embed", "ollama", "--regex"],
        &["discover", "x", "--embed", "ollama", "--in", "comments"],
        &["discover", "x", "--embed"],
    ] {
        assert_eq!(run(&root, args, &e).code, 2, "{args:?}");
    }
    assert_eq!(mock.count(), before);
}

#[test]
fn an_embed_in_flight_blocks_no_other_command() {
    let root = repo("emb-flight");
    let started = Arc::new(AtomicUsize::new(0));
    let flag = started.clone();
    let slow = server(move |b| {
        flag.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(6));
        ollama(b)
    });
    assert_eq!(run(&root, &["index"], &[]).code, 0);
    let mut child = std::process::Command::new(support::BIN)
        .args(["embed", "ollama", "--root"])
        .arg(&*root)
        .envs([
            ("SKIM_EMBED_ENDPOINT", slow.url.as_str()),
            ("SKIM_EMBED_MODEL", "m"),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let wait = Instant::now();
    while started.load(Ordering::SeqCst) == 0 {
        assert!(
            wait.elapsed() < Duration::from_secs(60),
            "embed sent nothing"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let t = Instant::now();
    write(
        &root,
        "src/extra.ts",
        "export function extra() { return 1; }\n",
    );
    for args in [
        &["index"][..],
        &["check", "--json"],
        &["discover", "retry", "--json"],
        &["discover", "retry", "--embed", "ollama", "--json"],
    ] {
        let r = run(&root, args, &env("http://127.0.0.1:9"));
        assert!(r.code == 0 || r.code == 1, "{args:?}: {}", r.stderr);
    }
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "blocked for {:?}",
        t.elapsed()
    );
    assert!(child.wait().unwrap().success());
}

/// A synthetic corpus: per concept, functions whose names and comments use its words but never the query's word.
fn corpus(root: &Path) {
    let groups: [(&str, &[&str]); 3] = [
        (
            "billing",
            &[
                "chargeCard",
                "billInvoice",
                "captureCharge",
                "refundInvoice",
                "cardBilling",
            ],
        ),
        (
            "account",
            &[
                "loginAccount",
                "userAccount",
                "accountLogin",
                "renameUser",
                "userLogin",
            ],
        ),
        (
            "tracing",
            &[
                "debugPrint",
                "printDebug",
                "logLine",
                "debugLog",
                "printLog",
            ],
        ),
    ];
    for (file, names) in groups {
        let body: String = names
            .iter()
            .map(|n| {
                format!("/** {n} step. */\nexport function {n}(x: number) {{\n  return x;\n}}\n")
            })
            .collect();
        write(root, &format!("src/{file}.ts"), &body);
    }
}

#[test]
fn fusion_recalls_what_text_misses_and_keeps_exact_names_first() {
    let root = TmpDir::canonical("emb-recall");
    write(&root, "package.json", "{\"name\":\"p\"}\n");
    corpus(&root);
    let mock = server(ollama);
    let e = env(&mock.url);
    assert_eq!(run(&root, &["embed", "ollama"], &e).code, 0);
    // query word -> the file whose five symbols are relevant
    let queries = [
        ("payment", "src/billing.ts"),
        ("again", "src/billing.ts"),
        ("signin user", "src/account.ts"),
        ("logging", "src/tracing.ts"),
    ];
    let recall = |embed: bool| {
        let mut hit = 0;
        for (q, file) in queries {
            let mut args = vec!["discover", q, "--in", "code", "--json"];
            if embed {
                args.extend(["--embed", "ollama"]);
            }
            let v = json_of(&run(&root, &args, &e));
            hit += symbols(&v)
                .iter()
                .take(5)
                .filter(|s| s.starts_with(file))
                .count();
        }
        hit
    };
    let (text, fused) = (recall(false), recall(true));
    // "again" names no symbol, and "signin" none of the account words: text finds 5 of 20 at most
    assert!(
        text <= 10 && fused >= 15 && fused > text,
        "recall@5: text {text}, fused {fused} of 20"
    );
    for name in ["captureCharge", "renameUser", "logLine"] {
        let v = json_of(&run(
            &root,
            &["discover", name, "--embed", "ollama", "--json"],
            &e,
        ));
        assert!(symbols(&v)[0].ends_with(&format!(":{name}")), "{name}: {v}");
    }
}
