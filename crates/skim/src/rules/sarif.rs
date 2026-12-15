//! SARIF 2.1.0 log for findings (src/rules/sarif.ts).

use std::collections::BTreeSet;

use super::assess::AssessedFinding;
use super::rule::rule_family;
use crate::js::{self, Object, Value};
use crate::model::FindingFact;

const SARIF_SCHEMA: &str =
    "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";

fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

/// A finding with the optional assessment a SARIF result carries.
pub struct SarifFinding<'a> {
    pub finding: &'a FindingFact,
    pub assessed: Option<&'a AssessedFinding>,
}

impl<'a> SarifFinding<'a> {
    pub fn plain(finding: &'a FindingFact) -> Self {
        SarifFinding {
            finding,
            assessed: None,
        }
    }
    pub fn assessed(a: &'a AssessedFinding) -> Self {
        SarifFinding {
            finding: &a.finding,
            assessed: Some(a),
        }
    }
}

/// SARIF 2.1.0 log for findings; ruleIds are the finding rule ids, with rule metadata from their family. Triaged
/// findings carry an external suppression, which code scanning shows as dismissed.
pub fn to_sarif(findings: &[SarifFinding], version: &str) -> Result<Value, String> {
    let rule_ids: Vec<String> = {
        let set: BTreeSet<&str> = findings
            .iter()
            .map(|f| f.finding.rule_id.as_str())
            .collect();
        let mut v: Vec<String> = set.into_iter().map(str::to_string).collect();
        js::sort_strings(&mut v);
        v
    };
    let mut rules = Vec::new();
    for id in &rule_ids {
        let meta = rule_family(id)?;
        rules.push(obj(vec![
            ("id", Value::str(id.clone())),
            ("name", Value::str(meta.title)),
            (
                "shortDescription",
                obj(vec![("text", Value::str(meta.title))]),
            ),
            (
                "fullDescription",
                obj(vec![("text", Value::str(meta.description))]),
            ),
        ]));
    }
    let results: Vec<Value> = findings
        .iter()
        .map(|sf| {
            let f = sf.finding;
            let index = rule_ids
                .iter()
                .position(|i| *i == f.rule_id)
                .expect("rule id listed");
            let mut r = vec![
                ("ruleId", Value::str(f.rule_id.clone())),
                ("ruleIndex", Value::Number(index as f64)),
                ("level", Value::str(f.severity.clone())),
                (
                    "message",
                    obj(vec![("text", Value::str(f.message.clone()))]),
                ),
                (
                    "locations",
                    Value::Array(vec![obj(vec![(
                        "physicalLocation",
                        obj(vec![
                            (
                                "artifactLocation",
                                obj(vec![
                                    ("uri", Value::str(f.location.file.clone())),
                                    ("uriBaseId", Value::str("%SRCROOT%")),
                                ]),
                            ),
                            (
                                "region",
                                obj(vec![
                                    ("startLine", Value::Number(f.location.start_line as f64)),
                                    ("endLine", Value::Number(f.location.end_line as f64)),
                                ]),
                            ),
                        ]),
                    )])]),
                ),
                (
                    "partialFingerprints",
                    obj(vec![("skimFindingId/v1", Value::str(f.id.clone()))]),
                ),
            ];
            let a = sf.assessed;
            if let Some(t) = a.and_then(|a| a.triage.as_ref()) {
                let justification = if t.note.is_empty() {
                    t.status.clone()
                } else {
                    format!("{}: {}", t.status, t.note)
                };
                r.push((
                    "suppressions",
                    Value::Array(vec![obj(vec![
                        ("kind", Value::str("external")),
                        ("status", Value::str("accepted")),
                        ("justification", Value::str(justification)),
                    ])]),
                ));
            }
            let mut props = vec![("evidence", f.evidence.clone())];
            if let Some(v) = a.and_then(|a| a.verdict.as_ref()) {
                props.push((
                    "verdict",
                    obj(vec![
                        ("verdict", Value::str(v.verdict.verdict.clone())),
                        ("probability", Value::Number(v.verdict.probability)),
                        ("model", Value::str(v.verdict.model.clone())),
                    ]),
                ));
            }
            if let Some(a) = a {
                props.push(("risk", Value::Number(a.risk as f64)));
                if let Some(o) = &a.owner {
                    props.push((
                        "owners",
                        Value::Array(o.owners.iter().cloned().map(Value::String).collect()),
                    ));
                }
            }
            r.push(("properties", obj(props)));
            obj(r)
        })
        .collect();
    Ok(obj(vec![
        ("$schema", Value::str(SARIF_SCHEMA)),
        ("version", Value::str("2.1.0")),
        (
            "runs",
            Value::Array(vec![obj(vec![
                (
                    "tool",
                    obj(vec![(
                        "driver",
                        obj(vec![
                            ("name", Value::str("skim")),
                            ("version", Value::str(version)),
                            (
                                "informationUri",
                                Value::str("https://github.com/minhtri2710/skim"),
                            ),
                            ("rules", Value::Array(rules)),
                        ]),
                    )]),
                ),
                ("columnKind", Value::str("unicodeCodePoints")),
                ("results", Value::Array(results)),
            ])]),
        ),
    ]))
}
