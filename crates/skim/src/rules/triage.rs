//! Triage decisions on findings (src/rules/triage.ts): <root>/.skim-triage.yaml, keyed by finding id.

use std::collections::HashMap;
use std::path::Path;

use crate::config::input::Input;
use skim_core::js::{self, Value};

pub const TRIAGE_FILE: &str = ".skim-triage.yaml";
pub const TRIAGE_STATUSES: &[&str] = &["false-positive", "accepted-risk", "wont-fix", "fixed"];

#[derive(Clone, Debug, PartialEq, Default, serde::Serialize)]
pub struct TriageEntry {
    #[serde(skip)]
    pub id: String,
    pub status: String,
    pub note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

fn full_id(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn entry(i: &mut Input) -> TriageEntry {
    i.object(|i| TriageEntry {
        id: i.field("id", |i| {
            let id = i.string();
            if !i.malformed && !full_id(&id) {
                i.error("a full skim finding id (64 hex digits)")
            }
            id
        }),
        status: i.field("status", |i| i.choice(TRIAGE_STATUSES)),
        note: i.field("note", |i| i.string()),
        by: i.optional("by", |i| i.string()),
    })
}

/// Triage decisions by finding id from <root>/.skim-triage.yaml, in file order; none without the file.
pub fn load_triage(root: &str) -> Result<Vec<TriageEntry>, String> {
    let path = Path::new(root).join(TRIAGE_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let doc = skim_core::yaml::parse(&crate::fsx::read_utf8(&path)?)?;
    if doc == Value::Null {
        return Ok(vec![]);
    }
    let out = Input::read(&doc, |i| i.list(entry))
        .map_err(|errors| format!("invalid {TRIAGE_FILE}: {}", errors.join("; ")))?;
    let mut seen = std::collections::HashSet::new();
    for entry in &out {
        if !seen.insert(&entry.id) {
            return Err(format!(
                "invalid {TRIAGE_FILE}: finding {} is listed twice",
                entry.id
            ));
        }
    }
    Ok(out)
}

pub fn triage_map(entries: Vec<TriageEntry>) -> HashMap<String, TriageEntry> {
    entries.into_iter().map(|e| (e.id.clone(), e)).collect()
}

/// The file text: a header and the entries by id, strings JSON-quoted (valid YAML), so a load and save is a no-op.
pub fn serialize_triage(entries: &[TriageEntry]) -> String {
    let mut sorted: Vec<&TriageEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| js::cmp_utf16(&a.id, &b.id));
    let mut lines = vec!["# Triage decisions on skim findings, written by `skim triage <id> <status>`. Ids are skim finding ids.".to_string(), String::new()];
    for e in sorted {
        lines.push(format!("- id: {}", js::quote(&e.id)));
        lines.push(format!("  status: {}", e.status));
        lines.push(format!("  note: {}", js::quote(&e.note)));
        if let Some(by) = &e.by {
            lines.push(format!("  by: {}", js::quote(by)));
        }
    }
    format!("{}\n", lines.join("\n"))
}

pub fn save_triage(root: &str, entries: &[TriageEntry]) -> Result<(), String> {
    let path = Path::new(root).join(TRIAGE_FILE);
    crate::fsx::write_atomic(&path, serialize_triage(entries).as_bytes())
        .map_err(|e| crate::fsx::message(&e, "open", Some(&path)))
}

impl TriageEntry {
    /// The entry without its id, as findings carry it.
    pub fn to_js(&self) -> Value {
        serde_json::to_value(self).expect("triage finding").into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;

    #[test]
    fn save_and_load_round_trip_sorted_and_without_file_is_empty() {
        let dir = TmpDir::new("triage-rt");
        let root = dir.str().to_string();
        assert!(load_triage(&root).unwrap().is_empty());
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let entries = vec![
            TriageEntry {
                id: b.clone(),
                status: "fixed".into(),
                note: "line1\n\"q\"".into(),
                by: Some("me".into()),
            },
            TriageEntry {
                id: a.clone(),
                status: "wont-fix".into(),
                note: String::new(),
                by: None,
            },
        ];
        save_triage(&root, &entries).unwrap();
        let loaded = load_triage(&root).unwrap();
        assert_eq!(
            loaded.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
            [a, b]
        );
        assert_eq!(
            loaded[0].to_js().to_json(),
            r#"{"status":"wont-fix","note":""}"#
        );
        assert_eq!(
            loaded[1].to_js().to_json(),
            r#"{"status":"fixed","note":"line1\n\"q\"","by":"me"}"#
        );
        assert_eq!(loaded[1].note, "line1\n\"q\"");
        assert_eq!(
            serialize_triage(&loaded),
            std::fs::read_to_string(Path::new(&root).join(TRIAGE_FILE)).unwrap()
        );
    }

    #[test]
    fn numeric_id_and_unicode_stay_strings() {
        let dir = TmpDir::new("triage-numeric");
        let entry = TriageEntry {
            id: "0".repeat(64),
            status: "fixed".into(),
            note: "😀: # yes".into(),
            by: Some("true".into()),
        };
        save_triage(dir.str(), std::slice::from_ref(&entry)).unwrap();
        assert_eq!(load_triage(dir.str()).unwrap(), [entry]);
    }

    #[test]
    fn invalid_files_name_the_problem() {
        let dir = TmpDir::new("triage-bad");
        let root = dir.str().to_string();
        let write = |t: &str| std::fs::write(Path::new(&root).join(TRIAGE_FILE), t).unwrap();
        write("- id: nope\n  status: fixed\n  note: x\n");
        assert_eq!(
            load_triage(&root).unwrap_err(),
            "invalid .skim-triage.yaml: 0.id: a full skim finding id (64 hex digits)"
        );
        let id = "c".repeat(64);
        write(&format!(
            "- id: {id}\n  status: fixed\n  note: x\n- id: {id}\n  status: fixed\n  note: y\n"
        ));
        assert_eq!(
            load_triage(&root).unwrap_err(),
            format!("invalid .skim-triage.yaml: finding {id} is listed twice")
        );
        write(&format!(
            "- id: {id}\n  status: maybe\n  note: x\n  extra: 1\n"
        ));
        assert_eq!(
            load_triage(&root).unwrap_err(),
            r#"invalid .skim-triage.yaml: 0.status: Invalid option: expected one of "false-positive"|"accepted-risk"|"wont-fix"|"fixed"; 0: Unrecognized key: "extra""#
        );
        write("- id: false\n  status: fixed\n  by: null\n- null\n");
        assert_eq!(
            load_triage(&root).unwrap_err(),
            "invalid .skim-triage.yaml: 0.id: Invalid input: expected string, received boolean; 0.note: Invalid input: expected string, received undefined; 0.by: Invalid input: expected string, received null; 1: Invalid input: expected object, received null"
        );
        write("null\n");
        assert!(load_triage(&root).unwrap().is_empty());
    }
}
