use super::*;

/// [source, exact serialized value or native error]. Includes malformed input,
/// non-string mapping keys, explicit tags and both schema versions.
const CASES: &str = include_str!("../../tests/fixtures/yaml-parse.json");

fn render(src: &str) -> String {
    match parse(src).and_then(|v| v.try_to_json()) {
        Ok(v) => v,
        Err(e) => format!("ERR {e}"),
    }
}

#[test]
fn parse_corpus() {
    let cases = crate::js::parse_json(CASES).unwrap();
    let mut failures = Vec::new();
    let all = cases.as_array().unwrap();
    for c in all {
        let pair = c.as_array().unwrap();
        let (src, want) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
        let got = render(src);
        if got != want {
            failures.push(format!("src={src:?}\n want={want:?}\n  got={got:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        all.len(),
        failures.join("\n")
    );
}

#[test]
fn alias_limits_apply_to_expanded_work_not_just_source_size() {
    let mut src = String::from("a: &a [1]\n");
    for (parent, child) in [
        ('a', 'b'),
        ('b', 'c'),
        ('c', 'd'),
        ('d', 'e'),
        ('e', 'f'),
        ('f', 'g'),
    ] {
        src.push_str(&format!("{child}: &{child} [*{parent}, *{parent}]\n"));
    }
    assert!(parse(&src).unwrap_err().contains("alias expansion limit"));
    assert!(parse("a: &x [*x]").is_err());
    assert!(documents("a: &x yes\n---\nb: *x").is_err());
    assert!(parse(&format!("{}0{}", "[".repeat(90), "]".repeat(90))).is_err());
}

#[test]
fn schema_is_document_local_and_quoted_merges_stay_literal() {
    let docs = documents("%YAML 1.1\n---\nbase: &b {enabled: on, mask: 017}\ntarget: {<<: *b, enabled: no, '<<': ok}\n...\n%YAML 1.2\n---\n[on, 017, 0o17]").unwrap();
    assert_eq!(
        docs[0].get("target").unwrap().value().to_json(),
        r#"{"mask":15,"enabled":false,"<<":"ok"}"#
    );
    assert_eq!(docs[1].value().to_json(), r#"["on",17,15]"#);
}

#[test]
fn duplicate_columns_are_utf16_and_aliases_have_use_lines() {
    assert_eq!(
        parse("{😀: 1, 😀: 2}").unwrap_err(),
        "duplicate mapping key at line 1, column 9"
    );
    let d = document("name: &n 😀\r\nother: *n").unwrap();
    let other = d.get("other").unwrap();
    assert_eq!((other.line, other.value()), (2, Value::str("😀")));
}
