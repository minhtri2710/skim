//! Triage decisions on findings (src/rules/triage.ts): <root>/.skim-triage.yaml, keyed by finding id.

use std::collections::HashMap;
use std::path::Path;

use crate::js::{self, Object, Value};
use crate::zod::{Check, Seg, array, enum_of, safe_parse, str, strict};

pub const TRIAGE_FILE: &str = ".skim-triage.yaml";
pub const TRIAGE_STATUSES: &[&str] = &["false-positive", "accepted-risk", "wont-fix", "fixed"];

#[derive(Clone, Debug, PartialEq)]
pub struct TriageEntry {
    pub id: String,
    pub status: String,
    pub note: String,
    pub by: Option<String>,
}

fn full_id(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn file_schema() -> crate::zod::S {
    let entry = strict(vec![
        (
            "id",
            str().check(Check::Regex(
                full_id,
                "a full skim finding id (64 hex digits)",
            )),
        ),
        ("status", enum_of(TRIAGE_STATUSES)),
        ("note", str()),
        ("by", str().optional()),
    ]);
    array(entry).nullable()
}

/// Triage decisions by finding id from <root>/.skim-triage.yaml, in file order; none without the file.
pub fn load_triage(root: &str) -> Result<Vec<TriageEntry>, String> {
    let path = Path::new(root).join(TRIAGE_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let doc = crate::yaml::parse(&crate::fsx::read_utf8(&path)?)?;
    let parsed = safe_parse(&file_schema(), Some(doc)).map_err(|issues| {
        let lines: Vec<String> = issues
            .iter()
            .map(|i| {
                let p = i
                    .path
                    .iter()
                    .map(|s| match s {
                        Seg::Key(k) => k.clone(),
                        Seg::Index(n) => n.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(".");
                format!(
                    "{}: {}",
                    if p.is_empty() { "(root)" } else { &p },
                    i.message
                )
            })
            .collect();
        format!("invalid {TRIAGE_FILE}: {}", lines.join("; "))
    })?;
    let mut out: Vec<TriageEntry> = Vec::new();
    for e in parsed.as_array().unwrap_or_default() {
        let o = e.as_object().expect("validated object");
        let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
        let entry = TriageEntry {
            id: text("id").unwrap(),
            status: text("status").unwrap(),
            note: text("note").unwrap(),
            by: text("by"),
        };
        if out.iter().any(|x| x.id == entry.id) {
            return Err(format!(
                "invalid {TRIAGE_FILE}: finding {} is listed twice",
                entry.id
            ));
        }
        out.push(entry);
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
        lines.push(format!("- id: {}", e.id));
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
    std::fs::write(&path, serialize_triage(entries))
        .map_err(|e| crate::fsx::message(&e, "open", Some(&path)))
}

impl TriageEntry {
    /// The entry without its id, as findings carry it.
    pub fn to_js(&self) -> Value {
        let mut o = Object::new();
        o.insert("status".into(), Value::str(self.status.clone()));
        o.insert("note".into(), Value::str(self.note.clone()));
        if let Some(by) = &self.by {
            o.insert("by".into(), Value::str(by.clone()));
        }
        Value::Object(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> String {
        let d = std::env::temp_dir().join(format!("skim-triage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.to_string_lossy().into_owned()
    }

    #[test]
    fn save_and_load_round_trip_sorted_and_without_file_is_empty() {
        let root = tmp("rt");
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
        assert_eq!(loaded[1].note, "line1\n\"q\"");
        assert_eq!(
            serialize_triage(&loaded),
            std::fs::read_to_string(Path::new(&root).join(TRIAGE_FILE)).unwrap()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_files_name_the_problem() {
        let root = tmp("bad");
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
        let err = load_triage(&root).unwrap_err();
        assert!(
            err.contains("0.status:") && err.contains("0: Unrecognized key"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
