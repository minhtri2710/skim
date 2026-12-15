use super::*;

/// Each case: [source, expected] where expected is the reference's `JSON.stringify(parse(src) ?? null)` or `ERR <message>`.
const CASES: &str = include_str!("../../tests/fixtures/yaml-parse.json");

fn render(src: &str) -> String {
    let (doc, _) = parse_document(src, Options::default());
    if let Some(e) = doc.errors.first() {
        return format!("ERR {}", e.message);
    }
    match tojs::document_to_js(&doc, 100.0) {
        Err(t) => format!("ERR {}", t.0),
        Ok((v, _)) => match v.try_to_json() {
            Ok(s) => s,
            Err(e) => format!("ERR {e}"),
        },
    }
}

#[test]
fn parse_matches_reference() {
    let cases = crate::js::parse_json(CASES).unwrap();
    let mut failures = Vec::new();
    let all = cases.as_array().unwrap();
    for c in all {
        let pair = c.as_array().unwrap();
        let (src, want) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
        // Dropped (platform trait): a JS string keeps an unpaired surrogate from a \u escape; a Rust str
        // cannot, so it becomes U+FFFD. Printed text already showed U+FFFD in the reference.
        if !want.starts_with("ERR") && (want.contains("\\ud8") || want.contains("\\udc")) {
            assert_eq!(render(src), want.replace("\\ud800", "\u{fffd}"));
            continue;
        }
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
