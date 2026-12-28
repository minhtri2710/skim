use super::*;

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
}

fn consent(p: &str, pairs: &[(&str, &str)]) -> std::result::Result<Embedder, String> {
    Embedder::consent(p, Caps::default(), false, &env(pairs))
}

#[test]
fn consent_comes_from_the_command_and_the_environment_only_and_keys_stay_with_their_host() {
    // ollama: loopback by default, a model must be named, no key needed
    assert_eq!(
        consent("ollama", &[]).unwrap_err(),
        "ollama has no default model: set SKIM_EMBED_MODEL"
    );
    let o = consent("ollama", &[("SKIM_EMBED_MODEL", "nomic-embed-text")]).unwrap();
    assert_eq!(
        (o.url(), o.label(), o.key.is_none()),
        (
            "http://localhost:11434/api/embed".to_string(),
            "ollama:nomic-embed-text".to_string(),
            true
        )
    );
    // openai's key goes to api.openai.com only; another endpoint needs its own key
    let a = consent("openai", &[("OPENAI_API_KEY", "k-openai")]).unwrap();
    assert_eq!(
        (a.url(), a.model.as_str(), a.key.as_deref()),
        (
            "https://api.openai.com/v1/embeddings".to_string(),
            "text-embedding-3-small",
            Some("k-openai")
        )
    );
    assert_eq!(
        consent(
            "openai",
            &[
                ("OPENAI_API_KEY", "k-openai"),
                ("SKIM_EMBED_ENDPOINT", "https://proxy.example")
            ]
        )
        .unwrap_err(),
        "no API key for https://proxy.example: set SKIM_EMBED_API_KEY"
    );
    let p = consent(
        "openai",
        &[
            ("OPENAI_API_KEY", "k-openai"),
            ("SKIM_EMBED_API_KEY", "k-proxy"),
            ("SKIM_EMBED_ENDPOINT", "HTTPS://Proxy.Example/"),
        ],
    )
    .unwrap();
    assert_eq!(
        (p.root.as_str(), p.key.as_deref()),
        ("https://proxy.example", Some("k-proxy"))
    );
    // System-1's settings never configure embeddings
    let s1 = consent(
        "ollama",
        &[
            ("SKIM_EMBED_MODEL", "m"),
            ("SKIM_SYSTEM1_ENDPOINT", "http://127.0.0.1:9"),
            ("SKIM_SYSTEM1_API_KEY", "k1"),
        ],
    )
    .unwrap();
    assert_eq!(
        (s1.root.as_str(), s1.key.is_none()),
        ("http://localhost:11434", true)
    );
    // a dry run needs no key
    assert!(Embedder::consent("openai", Caps::default(), true, &env(&[])).is_ok());
    for (endpoint, why) in [
        (
            "http://embed.example",
            "must use https (plain http only on loopback)",
        ),
        (
            "https://u:p@embed.example",
            "must be an http(s) server root without credentials, query or fragment",
        ),
        (
            "https://embed.example/?x=1",
            "must be an http(s) server root without credentials, query or fragment",
        ),
        (
            "file:///etc/passwd",
            "must be an http(s) server root without credentials, query or fragment",
        ),
        (
            "http:embed.example",
            "must be an http(s) server root without credentials, query or fragment",
        ),
    ] {
        assert_eq!(
            consent(
                "ollama",
                &[("SKIM_EMBED_MODEL", "m"), ("SKIM_EMBED_ENDPOINT", endpoint)]
            )
            .unwrap_err(),
            format!("embedding endpoint {endpoint} {why}")
        );
    }
    assert_eq!(
        consent("jev", &[]).unwrap_err(),
        "unknown embedding provider \"jev\"; use ollama, openai"
    );
    assert!(consent("ollama", &[("SKIM_EMBED_MODEL", "m\nx")]).is_err());
    assert!(!format!("{a:?}").contains("k-openai"));
}

#[test]
fn request_bodies_follow_each_wire() {
    let o = consent("ollama", &[("SKIM_EMBED_MODEL", "m")]).unwrap();
    let a = consent("openai", &[("OPENAI_API_KEY", "k")]).unwrap();
    let inputs = vec!["a".to_string(), "b".to_string()];
    let parse = |s: String| serde_json::from_str::<Json>(&s).unwrap();
    assert_eq!(
        parse(request_body(&o, &inputs)),
        json!({"model": "m", "input": ["a", "b"]})
    );
    assert_eq!(
        parse(request_body(&a, &inputs)),
        json!({"model": "text-embedding-3-small", "input": ["a", "b"], "encoding_format": "float"})
    );
}

#[test]
fn replies_are_checked_whole_and_a_bad_one_names_no_content() {
    let ok = parse_reply(
        Provider::Ollama,
        2,
        None,
        r#"{"embeddings": [[1, 0.5], [0, -2]]}"#,
    )
    .unwrap();
    assert_eq!(ok, vec![vec![1.0, 0.5], vec![0.0, -2.0]]);
    // openai: by index, whatever the order
    let ok = parse_reply(
        Provider::OpenAi,
        2,
        Some(2),
        r#"{"data": [{"index": 1, "embedding": [0, 1]}, {"index": 0, "embedding": [1, 0]}]}"#,
    )
    .unwrap();
    assert_eq!(ok, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    for (p, n, dims, text, why) in [
        (Provider::Ollama, 1, None, "<html>CANARY</html>", "not JSON"),
        (
            Provider::Ollama,
            1,
            None,
            r#"{"vectors": [[1]]}"#,
            "embeddings: missing",
        ),
        (
            Provider::Ollama,
            2,
            None,
            r#"{"embeddings": [[1]]}"#,
            "1 vectors for 2 inputs",
        ),
        (
            Provider::Ollama,
            2,
            None,
            r#"{"embeddings": [[1, 2], [1]]}"#,
            "vector 1: 1 dimensions, not 2",
        ),
        (
            Provider::Ollama,
            1,
            Some(3),
            r#"{"embeddings": [[1, 2]]}"#,
            "vector 0: 2 dimensions, not 3",
        ),
        (
            Provider::Ollama,
            1,
            None,
            r#"{"embeddings": [["CANARY"]]}"#,
            "vector 0: not finite numbers",
        ),
        (
            Provider::Ollama,
            1,
            None,
            r#"{"embeddings": [[1e999]]}"#,
            "not JSON",
        ),
        (
            Provider::Ollama,
            1,
            None,
            r#"{"embeddings": [[]]}"#,
            "vector 0: 0 dimensions",
        ),
        (
            Provider::Ollama,
            1,
            None,
            r#"{"embeddings": [[0, 0]]}"#,
            "vector 0: all zero",
        ),
        (
            Provider::Ollama,
            1,
            None,
            r#"{"embeddings": [{"x": 1}]}"#,
            "vector 0: not an array",
        ),
        (
            Provider::OpenAi,
            1,
            None,
            r#"{"object": "list"}"#,
            "data: missing",
        ),
        (
            Provider::OpenAi,
            2,
            None,
            r#"{"data": [{"index": 0, "embedding": [1]}, {"index": 0, "embedding": [1]}]}"#,
            "data[].index: repeated",
        ),
        (
            Provider::OpenAi,
            1,
            None,
            r#"{"data": [{"index": 5, "embedding": [1]}]}"#,
            "data[].index: missing or out of range",
        ),
        (
            Provider::OpenAi,
            1,
            None,
            r#"{"data": [{"index": 0}]}"#,
            "data[].embedding: missing",
        ),
    ] {
        assert_eq!(parse_reply(p, n, dims, text).unwrap_err(), why, "{text}");
    }
    let big = format!(
        r#"{{"embeddings": [[{}]]}}"#,
        vec!["1"; MAX_DIMS + 1].join(",")
    );
    assert_eq!(
        parse_reply(Provider::Ollama, 1, None, &big).unwrap_err(),
        format!("vector 0: {} dimensions", MAX_DIMS + 1)
    );
}

#[test]
fn int8_vectors_keep_the_cosine_order() {
    let a = [0.9f32, 0.1, -0.3, 0.05];
    let q = quantize(&a);
    assert_eq!(q.len(), 4);
    assert_eq!(q[0] as i8, 127);
    assert!((cosine(&a, &q).unwrap() - 1.0).abs() < 1e-3);
    let neg: Vec<f32> = a.iter().map(|x| -x).collect();
    assert!((cosine(&neg, &q).unwrap() + 1.0).abs() < 1e-3);
    // the int8 ranking of a few vectors equals the f32 one
    let docs = [
        [1.0f32, 0.0, 0.2, 0.0],
        [0.6, 0.6, 0.0, 0.1],
        [0.0, 1.0, 0.0, 0.3],
        [-0.5, 0.2, 0.9, 0.0],
    ];
    let query = [0.8f32, 0.3, 0.1, 0.0];
    let exact = |d: &[f32]| {
        let dot: f32 = d.iter().zip(&query).map(|(x, y)| x * y).sum();
        dot / (d.iter().map(|x| x * x).sum::<f32>().sqrt()
            * query.iter().map(|x| x * x).sum::<f32>().sqrt())
    };
    let order = |f: &dyn Fn(usize) -> f32| {
        let mut ix: Vec<usize> = (0..docs.len()).collect();
        ix.sort_by(|a, b| f(*b).total_cmp(&f(*a)));
        ix
    };
    assert_eq!(
        order(&|i| exact(&docs[i])),
        order(&|i| cosine(&query, &quantize(&docs[i])).unwrap())
    );
    assert_eq!(cosine(&a, &q[..3]), None);
    assert_eq!(cosine(&[0.0; 4], &q), None);
}

#[test]
fn fusion_adds_reciprocal_ranks_and_ties_share_a_rank() {
    let r = |xs: &[(&str, usize)]| {
        xs.iter()
            .map(|(a, b)| (a.to_string(), *b))
            .collect::<Vec<_>>()
    };
    let fused = rrf(&[
        r(&[("a", 1), ("b", 2)]),
        r(&[("c", 1), ("b", 2)]),
        r(&[("b", 1)]),
    ]);
    let ids: Vec<&str> = fused.iter().map(|(id, _)| id.as_str()).collect();
    // b: 1/62 + 1/62 + 1/61 beats a and c (1/61 each, tied, by id)
    assert_eq!(ids, ["b", "a", "c"]);
    assert!((fused[0].1 - (2.0 / 62.0 + 1.0 / 61.0)).abs() < 1e-12);
    let ranks = ranked_by(vec![
        ("x".into(), 0.5),
        ("y".into(), 0.9),
        ("z".into(), 0.5),
        ("w".into(), 0.1),
    ]);
    assert_eq!(ranks, r(&[("y", 1), ("x", 2), ("z", 2), ("w", 4)]));
}

#[test]
fn a_symbol_text_is_redacted_then_cut() {
    let long = format!(
        "  const key = \"AKIAIOSFODNN7EXAMPLE\";\n{}",
        "  x();\n".repeat(2000)
    );
    let src = format!("/** Doc. */\nexport function f() {{\n{long}}}\n");
    let lines: Vec<&str> = src.lines().collect();
    let s = SymbolFact {
        id: "src/a.ts#f".into(),
        kind: "function".into(),
        name: "f".into(),
        file: "src/a.ts".into(),
        range: skim_core::model::Range {
            start_line: 2,
            start_col: 0,
            end_line: lines.len() as i64,
            end_col: 1,
        },
        exported: true,
        signature: String::new(),
        body_hash: String::new(),
        decorators: vec![],
        concealed: String::new(),
    };
    let t = symbol_text(&s, &lines, "typescript");
    assert_eq!(js::utf16_len(&t), MAX_INPUT);
    assert!(
        t.starts_with("src/a.ts\nfunction f\n/** Doc. */\nexport function f() {"),
        "{t}"
    );
    assert!(!t.contains("AKIAIOSFODNN7EXAMPLE"), "{t}");
}

/// What skim embed reads: env files, files resolving outside the root and files changed since indexing are left out.
#[test]
fn only_quotable_files_as_indexed_are_read() {
    let t = crate::tmpdir::TmpDir::canonical("embed-read");
    let root = t.join("repo");
    let outside = t.join("outside");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("package.json"), "{\"name\":\"p\"}").unwrap();
    std::fs::write(root.join("src/a.ts"), "export function a() { return 1; }\n").unwrap();
    std::fs::write(root.join("src/b.ts"), "export function b() { return 2; }\n").unwrap();
    std::fs::write(outside.join("c.ts"), "export function c() { return 3; }\n").unwrap();
    std::os::unix::fs::symlink(outside.join("c.ts"), root.join("src/c.ts")).unwrap();
    let root = root.to_str().unwrap().to_string();
    let mut session = Session::new(&root, crate::store::open(&root).unwrap()).unwrap();
    session.refresh().unwrap();
    std::fs::write(
        t.join("repo/src/b.ts"),
        "export function b() { return 22; }\n",
    )
    .unwrap();
    let e = Embedder::consent(
        "ollama",
        Caps::default(),
        true,
        &env(&[("SKIM_EMBED_MODEL", "m")]),
    )
    .unwrap();
    let p = run(&session, &e).unwrap();
    let field = |k: &str| match &p.data {
        Value::Object(o) => o.get(k).cloned(),
        _ => None,
    };
    // the link out of the repository is no file of the workspace; the changed file is excluded
    assert!(session.store.get_file("src/c.ts").unwrap().is_none());
    assert_eq!(
        (field("symbols"), field("excluded")),
        (Some(Value::Number(1.0)), Some(Value::Number(1.0))),
        "{:?}",
        p.caveats
    );
}
