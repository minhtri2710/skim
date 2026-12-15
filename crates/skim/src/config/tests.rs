use super::*;

const CASES: &str = include_str!("../../tests/fixtures/rules-config.json");

#[test]
fn rules_config_matches_reference() {
    let cases = js::parse_json(CASES).unwrap();
    let all = cases.as_array().unwrap();
    let mut bad = Vec::new();
    for c in all {
        let p = c.as_array().unwrap();
        let (src, want) = (p[0].as_str().unwrap(), p[1].as_str().unwrap());
        let got = match crate::yaml::parse(src).and_then(|v| validate_rules(Some(v))) {
            Ok(c) => c.0.to_json(),
            Err(e) => format!("ERR {e}"),
        };
        if got != want {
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
