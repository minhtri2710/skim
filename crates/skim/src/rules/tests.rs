//! Differential tests of the taint phase against the reference (tests/fixtures/taint-ref.json from
//! $S/yp/taintgen.ts): the taint.test.ts and checkcache.test.ts scenarios and the taint corpus, each run cold, warm
//! and through its edits, comparing findings, analyzed files, compiler loads and cached files.

use std::path::Path;

use super::taint::taint_findings;
use crate::slice::source::SourceView;
use crate::tmpdir::TmpDir;
use skim_core::js::{self, Value};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == ".skim" {
            continue;
        }
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

fn put(root: &Path, files: &Value) {
    for (f, t) in files.as_object().unwrap().iter() {
        let p = root.join(&f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t.as_str().unwrap()).unwrap();
    }
}

fn get<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.as_object().and_then(|o| o.get(k)).unwrap_or(&Value::Null)
}

#[test]
fn taint_findings_match_reference() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture = js::parse_json(include_str!("../../tests/fixtures/taint-ref.json")).unwrap();
    let mut failures = Vec::new();
    let mut runs_checked = 0;
    for (name, want) in fixture.as_object().unwrap().iter() {
        let sc = get(want, "scenario");
        let _guard = TmpDir::new(&format!("taint-{}", name.replace('/', "-")));
        let tmp = _guard.to_path_buf();
        if let Some(base) = get(sc, "base").as_str() {
            copy_dir(&repo.join(base), &tmp);
        }
        put(&tmp, get(sc, "files"));
        let tmp = std::fs::canonicalize(&tmp).unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        let mut steps: Vec<(Value, Vec<String>)> =
            vec![(Value::Null, vec![]), (Value::Null, vec![])];
        for e in get(sc, "edits").as_array().unwrap_or(&[]) {
            let removed = get(e, "remove")
                .as_array()
                .unwrap_or(&[])
                .iter()
                .map(|r| r.as_str().unwrap().to_string())
                .collect();
            steps.push((get(e, "files").clone(), removed));
        }
        let want_runs = get(want, "runs").as_array().unwrap();
        assert_eq!(want_runs.len(), steps.len(), "{name} runs");
        for (i, ((files, removed), want_run)) in steps.iter().zip(want_runs).enumerate() {
            if !matches!(files, Value::Null) {
                put(&tmp, files);
            }
            for r in removed {
                std::fs::remove_file(tmp.join(r)).unwrap();
            }
            let ws = crate::workspace::load_workspace(tmp.to_str().unwrap()).unwrap();
            crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
            let source = SourceView::new(&ws, &store);
            let got = taint_findings(&ws, &store, &source, &ws.config, None).unwrap();
            let cached: Vec<Value> = store
                .list_check_cache("taint")
                .unwrap()
                .into_iter()
                .map(|r| Value::str(r.file))
                .collect();
            let got = Value::Object(
                [
                    (
                        "findings".to_string(),
                        Value::Array(got.findings.iter().map(|f| f.to_js()).collect()),
                    ),
                    (
                        "analyzed".to_string(),
                        Value::Array(got.analyzed.iter().map(|a| Value::str(a.clone())).collect()),
                    ),
                    ("loads".to_string(), Value::Bool(source.loads.get() > 0)),
                    ("cached".to_string(), Value::Array(cached)),
                ]
                .into_iter()
                .collect(),
            );
            let got = js::parse_json(&got.to_json().replace(ws.root.as_str(), "<ROOT>")).unwrap();
            runs_checked += 1;
            for key in ["findings", "analyzed", "loads", "cached"] {
                let (g, w) = (get(&got, key).to_json(), get(want_run, key).to_json());
                if g != w {
                    failures.push(format!(
                        "{name} run {i} {key}\n  want {}\n  got  {}",
                        js::slice_utf16(&w, 0, 3000),
                        js::slice_utf16(&g, 0, 3000)
                    ));
                }
            }
        }
    }
    assert_eq!(runs_checked, 45);
    assert!(
        failures.is_empty(),
        "{} of {runs_checked} runs differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// taint.test.ts "tree cache of the syntax taint analyzer": at most TREE_CACHE trees held, the helper parsed again
/// after its eviction, the flow into it still found, and dispose frees every tree.
#[test]
fn syntax_taint_tree_cache_is_bounded() {
    use crate::slice::taint_syntax::{CallSites, SyntaxTaintAnalyzer, TREE_CACHE};
    let fixture = js::parse_json(include_str!("../../tests/fixtures/taint-ref.json")).unwrap();
    let sc = get(get(&fixture, "lru"), "scenario");
    let tmp = TmpDir::new("taint-lru");
    put(&tmp, get(sc, "files"));
    let ws = crate::workspace::load_workspace(tmp.to_str().unwrap()).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
    let files: Vec<String> = store
        .list_files()
        .unwrap()
        .into_iter()
        .filter(|f| f.language == "python")
        .map(|f| f.path)
        .collect();
    let sites = CallSites::new(
        store.list_edges(Some("calls")).unwrap(),
        store.list_symbols(None).unwrap(),
    );
    let cfg = super::taint_catalog::compile_taint(&ws.config).unwrap();
    let root = ws.root.clone();
    let mut analyzer = SyntaxTaintAnalyzer::new(&cfg, &sites, move |f| {
        std::fs::read_to_string(Path::new(&root).join(f)).map_err(|e| e.to_string())
    });
    let mut hits = Vec::new();
    for f in &files {
        hits.extend(analyzer.analyze_file(f, "python").unwrap());
        assert!(analyzer.cached() <= TREE_CACHE);
    }
    assert!(
        analyzer.parses > files.len(),
        "repo.py parsed again after its eviction"
    );
    analyzer.dispose();
    assert_eq!(analyzer.cached(), 0);
    let app_lines = get(get(sc, "files"), "py/app.py")
        .as_str()
        .unwrap()
        .split('\n')
        .count();
    let got: Vec<String> = hits
        .iter()
        .map(|h| {
            format!(
                "{} {}:{} from {}",
                h.rule, h.sink.file, h.sink.start_line, h.trace.at
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![format!(
            "sql-injection py/repo.py:2 from py/app.py:{}",
            app_lines - 1
        )]
    );
}

fn pattern_run(root: &Path, store: &crate::store::Store) -> Result<(Value, usize), String> {
    let ws = crate::workspace::load_workspace(root.to_str().unwrap())?;
    crate::index::index_workspace(&ws, store, &crate::index::frontend::Native)
        .map_err(|e| e.to_string())?;
    let source = SourceView::new(&ws, store);
    let got = super::pattern::pattern_findings(&ws, store, &source, &ws.config)?;
    let v = Value::Object(
        [
            (
                "findings".to_string(),
                Value::Array(got.findings.iter().map(|f| f.to_js()).collect()),
            ),
            (
                "analyzed".to_string(),
                Value::Array(got.analyzed.iter().map(|a| Value::str(a.clone())).collect()),
            ),
        ]
        .into_iter()
        .collect(),
    );
    Ok((
        js::parse_json(&v.to_json().replace(ws.root.as_str(), "<ROOT>")).unwrap(),
        source.loads.get(),
    ))
}

/// pattern.test.ts runs and checkcache/corpus scenarios against the reference (tests/fixtures/pattern-ref.json from
/// $S/yp/patterngen.ts): findings or the error, analyzed files, compiler loads and cached files.
#[test]
fn pattern_findings_match_reference() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture = js::parse_json(include_str!("../../tests/fixtures/pattern-ref.json")).unwrap();
    let tsconfig = std::fs::read_to_string(repo.join("test/fixtures/app/tsconfig.json")).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    for (i, run) in get(&fixture, "runs").as_array().unwrap().iter().enumerate() {
        let tmp = TmpDir::new(&format!("pattern-{i}"));
        put(&tmp, get(run, "files"));
        std::fs::write(tmp.join("tsconfig.json"), &tsconfig).unwrap();
        std::fs::write(
            tmp.join(".skim-rules.yaml"),
            get(run, "yaml").as_str().unwrap(),
        )
        .unwrap();
        let tmp = std::fs::canonicalize(&tmp).unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        checked += 1;
        match (pattern_run(&tmp, &store), get(run, "error").as_str()) {
            (Ok((got, _)), None) => {
                for key in ["findings", "analyzed"] {
                    let (g, w) = (get(&got, key).to_json(), get(run, key).to_json());
                    if g != w {
                        failures.push(format!(
                            "run {i} {key}\n  want {}\n  got  {}",
                            js::slice_utf16(&w, 0, 3000),
                            js::slice_utf16(&g, 0, 3000)
                        ));
                    }
                }
            }
            (Err(e), Some(w)) if e == w => {}
            (got, want) => failures.push(format!(
                "run {i}: want error {want:?}, got {:?}",
                got.map(|g| g.0.to_json())
            )),
        }
    }
    for (name, want) in fixture.as_object().unwrap().iter() {
        if name == "runs" {
            continue;
        }
        let sc = get(want, "scenario");
        let _guard = TmpDir::new(&format!("pattern-{}", name.replace('/', "-")));
        let tmp = _guard.to_path_buf();
        if let Some(base) = get(sc, "base").as_str() {
            copy_dir(&repo.join(base), &tmp);
        }
        put(&tmp, get(sc, "files"));
        let tmp = std::fs::canonicalize(&tmp).unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        let mut steps: Vec<(Value, Vec<String>)> =
            vec![(Value::Null, vec![]), (Value::Null, vec![])];
        for e in get(sc, "edits").as_array().unwrap_or(&[]) {
            let removed = get(e, "remove")
                .as_array()
                .unwrap_or(&[])
                .iter()
                .map(|r| r.as_str().unwrap().to_string())
                .collect();
            steps.push((get(e, "files").clone(), removed));
        }
        let want_runs = get(want, "runs").as_array().unwrap();
        assert_eq!(want_runs.len(), steps.len(), "{name} runs");
        for (i, ((files, removed), want_run)) in steps.iter().zip(want_runs).enumerate() {
            if !matches!(files, Value::Null) {
                put(&tmp, files);
            }
            for r in removed {
                std::fs::remove_file(tmp.join(r)).unwrap();
            }
            let (got, loads) = pattern_run(&tmp, &store).unwrap();
            let cached: Vec<Value> = store
                .list_check_cache("pattern")
                .unwrap()
                .into_iter()
                .map(|r| Value::str(r.file))
                .collect();
            checked += 1;
            let mut pairs = vec![
                (
                    "findings",
                    get(&got, "findings").to_json(),
                    get(want_run, "findings").to_json(),
                ),
                (
                    "analyzed",
                    get(&got, "analyzed").to_json(),
                    get(want_run, "analyzed").to_json(),
                ),
                (
                    "cached",
                    Value::Array(cached).to_json(),
                    get(want_run, "cached").to_json(),
                ),
            ];
            pairs.push((
                "loads",
                Value::Number(loads as f64).to_json(),
                get(want_run, "loads").to_json(),
            ));
            for (key, g, w) in pairs {
                if g != w {
                    failures.push(format!(
                        "{name} run {i} {key}\n  want {}\n  got  {}",
                        js::slice_utf16(&w, 0, 3000),
                        js::slice_utf16(&g, 0, 3000)
                    ));
                }
            }
        }
    }
    assert_eq!(checked, 23 + 29);
    assert!(
        failures.is_empty(),
        "{} of {checked} runs differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// pattern.test.ts "required words".
#[test]
fn pattern_required_words() {
    use super::pattern::{Need, compile_pattern_rule, satisfies};
    fn show(n: &Need) -> String {
        match n {
            Need::True => "*".into(),
            Need::Word(w) => w.clone(),
            Need::And(of) => format!("({})", of.iter().map(show).collect::<Vec<_>>().join(" & ")),
            Need::Or(of) => format!("({})", of.iter().map(show).collect::<Vec<_>>().join(" | ")),
        }
    }
    let need = |rule: &str| {
        let mut r = js::parse_json(rule).unwrap();
        if let Value::Object(o) = &mut r {
            o.insert("id".into(), Value::str("builtin/t"));
            o.insert("severity".into(), Value::str("error"));
            o.insert("message".into(), Value::str("m"));
        }
        let r = crate::config::builtin_pattern(&r).unwrap();
        show(&compile_pattern_rule(&r).unwrap().need)
    };
    assert_eq!(
        need(r#"{"language":"typescript","pattern":"$DB.query(`$$$`, $X)"}"#),
        "query"
    );
    assert_eq!(
        need(r#"{"language":"typescript","pattern":"jwt.sign($P, \"$S\")"}"#),
        "(jwt & sign)"
    );
    assert_eq!(
        need(r#"{"language":"python","pattern":"cursor.execute(f\"$$$Q\")"}"#),
        "(cursor & execute)"
    );
    assert_eq!(
        need(r#"{"language":"python","any":["os.system($X)","subprocess.call($X)"]}"#),
        "((os & system) | (call & subprocess))"
    );
    assert_eq!(
        need(r#"{"language":"python","any":["os.system($X)","$F($X)"]}"#),
        "*"
    );
    assert_eq!(
        need(r#"{"language":"python","all":["$F($X)","eval($X)",{"not":"safe($X)"}]}"#),
        "eval"
    );
    assert_eq!(
        need(r#"{"language":"python","pattern":"$F($X)","inside":"def handler($$$):\n    $$$"}"#),
        "(def & handler)"
    );
    assert_eq!(
        need(
            r#"{"language":"typescript","pattern":"$DB.$M($Q)","where":{"M":{"regex":"^(query|\\$queryRawUnsafe)$"}}}"#
        ),
        "(query | $queryRawUnsafe)"
    );
    assert_eq!(
        need(r#"{"language":"typescript","pattern":"$DB.$M($Q)","where":{"M":{"regex":"^exec"}}}"#),
        "*"
    );
    assert_eq!(
        need(
            r#"{"language":"typescript","pattern":"$DB.$M($Q)","where":{"M":{"regex":"(?i)^(query)$"}}}"#
        ),
        "*"
    );
    let n = Need::And(vec![
        Need::Word("jwt".into()),
        Need::Or(vec![Need::Word("sign".into()), Need::Word("verify".into())]),
    ]);
    assert!(satisfies(&n, "import jwt\njwt.verify(t)"));
    assert!(!satisfies(&n, "import jwt\n"));
    assert!(satisfies(&Need::True, ""));
}

/// The fake secret values: assembled from harmless parts so no source holds a string a secret scanner matches.
fn fake_secrets() -> Vec<(&'static str, String)> {
    fn b64url(bytes: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let n = (c[0] as u32) << 16
                | (*c.get(1).unwrap_or(&0) as u32) << 8
                | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..=c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out
    }
    let j = |parts: &[&str]| parts.concat();
    let e0 = "EXAMPLE0";
    vec![
        ("awsAccessKey", j(&["AK", "IA", "IOSFODNN7", "EXAMPLE"])),
        ("githubToken", j(&["gh", "p_", &e0.repeat(4), "EXAM"])),
        (
            "gitlabToken",
            j(&["gl", "pat-", &"EXAMPLE".repeat(2), &"0".repeat(6)]),
        ),
        (
            "slackToken",
            j(&["xo", "xb-", &"0".repeat(12), "-", &"EXAMPLE".repeat(2)]),
        ),
        ("stripeKey", j(&["sk", "_test_", &e0.repeat(3), "0"])),
        (
            "openaiKey",
            j(&["sk-", "proj-", &e0.repeat(3), "T3Blbk", "FJ", &e0.repeat(3)]),
        ),
        ("googleApiKey", j(&["AI", "za", &e0.repeat(4), "EXA"])),
        (
            "jwt",
            [
                b64url(br#"{"alg":"HS256","typ":"JWT"}"#),
                b64url(br#"{"sub":"1234567890","name":"John Doe","iat":1516239022}"#),
                e0.repeat(5),
            ]
            .join("."),
        ),
        ("privateKeyBody", "EXAMPLE".repeat(5)),
        ("dbPassword", j(&["Xq9#vT2m", "Lp8$wZ4n", "Rk7!"])),
        ("lowEntropy", "a".repeat(20)),
        (
            "allowlisted",
            j(&["EXAMPLE-allowlisted-", "0Xq9vT2m", "Lp8wZ"]),
        ),
        (
            "databaseUrl",
            j(&[
                "postgres",
                "://app:",
                "Xq9vT2m",
                "Lp8wZ4nRk",
                "@db.example.com/app",
            ]),
        ),
        ("dockerToken", j(&["Zt7Qp2Lm", "9Xw4Rk8Vn3Bc"])),
        ("committedEnv", j(&["Hk3$pQ8z", "W1mN6vB4xR9t"])),
        ("localEnv", j(&["Mn4$kL9p", "Q2wX7zR5vB8t"])),
    ]
}

/// The scan phase against the reference (tests/fixtures/scan-ref.json from $S/yp/scangen.ts): scan.test.ts's infra
/// git workspace with tracked and untracked fake secrets, the checkcache scenario and fixture/corpus directories, cold,
/// warm and through edits; findings, analyzed and cached files. No finding may hold a full fake secret value.
#[test]
fn scan_findings_match_reference() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture = js::parse_json(include_str!("../../tests/fixtures/scan-ref.json")).unwrap();
    let fakes = fake_secrets();
    let unmask = |v: &Value| -> Value {
        let mut out = js::Object::new();
        for (f, t) in v.as_object().unwrap().iter() {
            let mut s = t.as_str().unwrap().to_string();
            for (k, x) in &fakes {
                s = s.replace(&format!("<FAKE:{k}>"), x);
            }
            out.insert(f.clone(), Value::str(s));
        }
        Value::Object(out)
    };
    let mut failures = Vec::new();
    let mut runs_checked = 0;
    for (name, want) in fixture.as_object().unwrap().iter() {
        let sc = get(want, "scenario");
        let _guard = TmpDir::new(&format!("scan-{}", name.replace('/', "-")));
        let tmp = _guard.to_path_buf();
        if let Some(base) = get(sc, "base").as_str() {
            copy_dir(&repo.join(base), &tmp);
        }
        put(&tmp, &unmask(get(sc, "files")));
        if let Value::Object(_) = get(sc, "git") {
            for args in get(get(sc, "git"), "add").as_array().unwrap() {
                let args: Vec<&str> = args
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap())
                    .collect();
                let ok = std::process::Command::new("git")
                    .args(&args)
                    .current_dir(&tmp)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .status()
                    .unwrap()
                    .success();
                assert!(ok, "git {args:?}");
            }
            // skim's git calls inherit the environment: the scenario repository ignores only what its own files say
            // (a developer's global excludes would hide the untracked .env.local the scan must read)
            let ok = std::process::Command::new("git")
                .args(["config", "core.excludesFile", "/dev/null"])
                .current_dir(&tmp)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success();
            assert!(ok, "git config core.excludesFile");
            put(&tmp, &unmask(get(get(sc, "git"), "after")));
        }
        let tmp = std::fs::canonicalize(&tmp).unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        let mut steps: Vec<(Value, Vec<String>)> =
            vec![(Value::Null, vec![]), (Value::Null, vec![])];
        for e in get(sc, "edits").as_array().unwrap_or(&[]) {
            let removed = get(e, "remove")
                .as_array()
                .unwrap_or(&[])
                .iter()
                .map(|r| r.as_str().unwrap().to_string())
                .collect();
            steps.push((get(e, "files").clone(), removed));
        }
        let want_runs = get(want, "runs").as_array().unwrap();
        assert_eq!(want_runs.len(), steps.len(), "{name} runs");
        for (i, ((files, removed), want_run)) in steps.iter().zip(want_runs).enumerate() {
            if !matches!(files, Value::Null) {
                put(&tmp, files);
            }
            for r in removed {
                std::fs::remove_file(tmp.join(r)).unwrap();
            }
            let ws = crate::workspace::load_workspace(tmp.to_str().unwrap()).unwrap();
            crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
            let got = crate::scan::run::scan_findings(&ws, &store).unwrap();
            let cached: Vec<Value> = store
                .list_check_cache("scan")
                .unwrap()
                .into_iter()
                .map(|r| Value::str(r.file))
                .collect();
            let got = Value::Object(
                [
                    (
                        "findings".to_string(),
                        Value::Array(got.findings.iter().map(|f| f.to_js()).collect()),
                    ),
                    (
                        "analyzed".to_string(),
                        Value::Array(got.analyzed.iter().map(|a| Value::str(a.clone())).collect()),
                    ),
                    ("cached".to_string(), Value::Array(cached)),
                ]
                .into_iter()
                .collect(),
            );
            let text = got.to_json();
            for (k, x) in &fakes {
                assert!(
                    !text.contains(x.as_str()),
                    "{name} run {i}: fake secret {k} unredacted"
                );
            }
            let got = js::parse_json(&text.replace(ws.root.as_str(), "<ROOT>")).unwrap();
            runs_checked += 1;
            for key in ["findings", "analyzed", "cached"] {
                let (g, w) = (get(&got, key).to_json(), get(want_run, key).to_json());
                if g != w {
                    failures.push(format!(
                        "{name} run {i} {key}\n  want {}\n  got  {}",
                        js::slice_utf16(&w, 0, 4000),
                        js::slice_utf16(&g, 0, 4000)
                    ));
                }
            }
        }
    }
    assert_eq!(runs_checked, 23);
    assert!(
        failures.is_empty(),
        "{} of {runs_checked} runs differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The scan reads the untracked files git does not ignore and none of those the repository's .gitignore names.
#[test]
fn scan_reads_untracked_files_and_skips_ignored_ones() {
    let tmp = TmpDir::canonical("scan-ignored");
    std::fs::create_dir_all(&*tmp).unwrap();
    let local = fake_secrets()
        .into_iter()
        .find(|(k, _)| *k == "localEnv")
        .unwrap()
        .1;
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(&*tmp)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "core.excludesFile", "/dev/null"]);
    std::fs::write(tmp.join(".gitignore"), ".env.production.local\n").unwrap();
    for f in [".env.local", ".env.production.local"] {
        std::fs::write(tmp.join(f), format!("SESSION_SECRET={local}\n")).unwrap();
    }
    let ws = crate::workspace::load_workspace(tmp.str()).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
    let got = crate::scan::run::scan_findings(&ws, &store).unwrap();
    assert_eq!(got.analyzed, [".env.local", ".gitignore"]);
    let found: Vec<(&str, &str)> = got
        .findings
        .iter()
        .map(|f| (f.rule_id.as_str(), f.location.file.as_str()))
        .collect();
    assert_eq!(found, [("secrets:generic", ".env.local")]);
}

#[test]
fn scan_redacts_to_four_characters_and_length() {
    let aws = &fake_secrets()[0].1;
    assert_eq!(crate::scan::redact(aws), "AKIA...[20 chars]");
}
