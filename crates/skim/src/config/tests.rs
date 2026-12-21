use super::*;

const CASES: &str = include_str!("../../tests/fixtures/rules-config.json");

#[test]
fn rules_config_matches_reference() {
    let all: Vec<(String, String)> = serde_json::from_str(CASES).unwrap();
    assert_eq!(all.len(), 290);
    let mut bad = Vec::new();
    for (src, want) in &all {
        let got = match skim_core::yaml::parse(src).and_then(|v| validate_rules(Some(v))) {
            Ok(c) => c.to_canonical_json(),
            Err(e) => format!("ERR {e}"),
        };
        if &got != want {
            bad.push(format!("src={src:?}\n want={want}\n  got={got}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {} differ:\n{}",
        bad.len(),
        all.len(),
        bad.join("\n")
    );
}

#[test]
fn normalized_settings_keep_command_order_and_the_repository_cannot_enable_system1() {
    let raw = skim_core::yaml::parse(
        r#"
lsp: {servers: {rust: {command: [ra]}, python: {command: [py, --stdio]}}}
unusedFile: null
serviceBoundary: {}
"#,
    )
    .unwrap();
    let cfg = validate_rules(Some(raw)).unwrap();
    // Typed fields are populated directly without eager Value serialization on load
    assert!(
        cfg.document.get().is_none(),
        "document must stay lazy on load"
    );
    assert!(!cfg.rules().lsp.enabled);
    assert_eq!(cfg.rules().lsp.timeout_ms, 10000);
    assert_eq!(cfg.rules().lsp.concurrency, 4);
    assert_eq!(cfg.rules().lsp.servers.len(), 2);
    assert_eq!(cfg.rules().lsp.servers[0].0, "python");
    assert_eq!(cfg.rules().lsp.servers[0].1.command, ["py", "--stdio"]);
    assert_eq!(cfg.rules().lsp.servers[1].0, "rust");
    assert_eq!(cfg.rules().lsp.servers[1].1.command, ["ra"]);
    assert!(cfg.rules().unused_file.is_none());
    assert_eq!(
        cfg.rules().service_boundary,
        Some(Boundary {
            severity: Warning,
            allow: vec![],
        })
    );
    assert_eq!(cfg.test_files(), DEFAULT_TEST_FILES);
    assert!(cfg.strings("exoticRequireStrings").is_empty());
    assert!(cfg.strings("nonexistentKey").is_empty());
    assert!(
        cfg.document.get().is_none(),
        "typed accessors must not materialize document"
    );

    // Legacy string-key accessors stay compatible and never panic on unknown keys
    assert_eq!(cfg.get("nonexistentKey"), &Value::Null);
    assert_eq!(
        cfg.get("lsp").to_json(),
        r#"{"enabled":false,"servers":{"python":{"command":["py","--stdio"]},"rust":{"command":["ra"]}},"timeoutMs":10000,"concurrency":4}"#
    );
    assert_eq!(cfg.get("unusedFile"), &Value::Null);
    assert_eq!(
        cfg.get("serviceBoundary").to_json(),
        r#"{"severity":"warning","allow":[]}"#
    );
    // System-1 consent is per invocation (--system1): a repository key is an error, never a setting
    let err = validate_rules(Some(
        skim_core::yaml::parse(
            "decision: {enabled: true, endpoint: 'https://judge.example', model: m}",
        )
        .unwrap(),
    ))
    .unwrap_err();
    assert!(err.contains("Unrecognized key: \"decision\""), "{err}");
}

#[test]
fn domain_terms_are_declarative_and_keyed_by_words_without_diacritics() {
    let cfg = validate_rules(Some(
        skim_core::yaml::parse(
            "terms:\n - {phrase: Lãi suất, targets: [py/i.py:calcular_interés], note: Vietnamese}\n - {phrase: refund flow, targets: [a.ts:refund, b.ts:Refunds.run]}\n",
        )
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(cfg.terms.len(), 2);
    assert_eq!(cfg.terms[0].key(), "lai suat");
    assert_eq!(term_key("lai-Suat"), "lai suat");
    assert_eq!(term_key("refundFlow"), cfg.terms[1].key());
    assert_eq!(cfg.terms[1].targets, ["a.ts:refund", "b.ts:Refunds.run"]);
    // terms are not an index or rule input: the rules struct every salt reads is the same without them
    assert_eq!(
        cfg.rules(),
        validate_rules(None).unwrap().rules(),
        "terms leave the typed rules unchanged"
    );
    assert_eq!(
        cfg.to_canonical_json(),
        validate_rules(None).unwrap().to_canonical_json(),
        "terms leave the canonical rule JSON unchanged"
    );
    let err = validate_rules(Some(
        skim_core::yaml::parse(
            "terms:\n - {phrase: Lai suat, targets: [x]}\n - {phrase: 'LÃI-SUẤT', targets: [y]}\n - {phrase: '--', targets: [z]}\n - {phrase: 'a:b', targets: [z]}\n - {phrase: p, targets: []}\n - {phrase: q, targets: [z], run: 'curl x'}\n",
        )
        .unwrap(),
    ))
    .unwrap_err();
    assert_eq!(
        err,
        r#"invalid .skim-rules.yaml:
  terms.2.phrase: a phrase needs at least one word
  terms.3.phrase: a phrase must not contain ':' (it would read as a target)
  terms.4.targets: Too small: expected array to have >=1 items
  terms.5: Unrecognized key: "run"
  terms.1: phrase "LÃI-SUẤT" has the key of terms.0 "Lai suat""#
    );
}

#[test]
fn recursive_formulas_distinguish_malformed_terms_from_empty_terms() {
    let raw = skim_core::yaml::parse(
        r#"
patterns:
 - id: one
   language: go
   message: m
   any: [{not: z}, {all: [{not: {any: []}}]}, {any: [false]}, {all: [x], extra: true}]
   where: {X: {}, $Y: {type: '(?i)['}}
 - {id: two, language: go, message: m, pattern: a, all: [b]}
"#,
    )
    .unwrap();
    assert_eq!(
        validate_rules(Some(raw)).unwrap_err(),
        r#"invalid .skim-rules.yaml:
  patterns.0.any.0: Invalid input
  patterns.0.any.1.all.0.not.any: Too small: expected array to have >=1 items
  patterns.0.any.2: Invalid input
  patterns.0.any.3: Unrecognized key: "extra"
  patterns.0.where.X: set regex and/or type
  patterns.0.where.$Y.type: invalid regular expression
  patterns.1: set exactly one of pattern, any or all"#
    );
}

#[test]
fn pack_and_user_rules_share_defaults_but_not_the_id_namespace() {
    let source = "{id: builtin/x, language: go, message: m, all: [a, {not: {any: [b, c]}}]}";
    let rule = skim_core::yaml::parse(source).unwrap();
    assert_eq!(
        builtin_pattern(&rule).unwrap().to_json(),
        r#"{"id":"builtin/x","language":"go","severity":"warning","message":"m","all":["a",{"not":{"any":["b","c"]}}],"where":{},"redact":[],"confidence":1}"#
    );
    let raw = skim_core::yaml::parse(&format!("patterns: [{source}]")).unwrap();
    assert_eq!(
        validate_rules(Some(raw)).unwrap_err(),
        "invalid .skim-rules.yaml:\n  patterns.0.id: use lowercase letters, digits and '-'"
    );
    let user = skim_core::yaml::parse(&source.replace("builtin/x", "x")).unwrap();
    assert_eq!(
        builtin_pattern(&user).unwrap_err(),
        r"id: Invalid string: must match pattern /^builtin\/[a-z0-9-]+$/"
    );
}
