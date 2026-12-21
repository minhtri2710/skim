//! Import graph around one file, any indexed language (src/nav/deps.ts).

use std::collections::BTreeMap;

use super::context::NavContext;
use crate::error::{Result, target};
use crate::slice::target::normalize_file;
use skim_core::js::{self, Value};
use skim_core::model::module_id;
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, Section, obj};

#[derive(Clone)]
struct DepEdge {
    file: String,
    /// Import lines in the importing file.
    lines: Vec<i64>,
    source: String,
    confidence: f64,
}

fn file_of_module(id: &str) -> &str {
    &id[..id.find('#').unwrap_or(0)]
}

fn add_line(lines: &mut Vec<i64>, line: i64) {
    if !lines.contains(&line) {
        lines.push(line);
    }
}

fn nums(v: &[i64]) -> Value {
    Value::Array(v.iter().map(|n| Value::Number(*n as f64)).collect())
}

fn at(lines: &[i64]) -> String {
    let mut l = lines.to_vec();
    l.sort();
    format!(
        "line{} {}",
        if l.len() > 1 { "s" } else { "" },
        l.iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Entries by key in UTF-16 order.
fn sorted<T: Clone>(m: &BTreeMap<String, T>) -> Vec<T> {
    let mut v: Vec<(&String, &T)> = m.iter().collect();
    v.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
    v.into_iter().map(|(_, x)| x.clone()).collect()
}

fn dep_js(d: &DepEdge) -> Value {
    obj(vec![
        ("file", Value::str(d.file.clone())),
        ("lines", nums(&d.lines)),
        ("source", Value::str(d.source.clone())),
        ("confidence", Value::Number(d.confidence)),
    ])
}

pub fn deps(ctx: &NavContext, file_text: &str) -> Result<Packet> {
    let file = normalize_file(file_text, ctx.workspace);
    let Some(fact) = ctx.store.get_file(&file)? else {
        return target(format!("\"{file}\" is not an indexed file"));
    };
    let mut internal: BTreeMap<String, DepEdge> = BTreeMap::new();
    let mut external: BTreeMap<String, (String, Vec<i64>)> = BTreeMap::new();
    let mut unresolved: BTreeMap<String, (String, Vec<i64>)> = BTreeMap::new();
    let mut evidence: Vec<EvidenceSource> = Vec::new();
    for e in ctx.store.edges_from(&module_id(&file), None)? {
        if e.kind != "imports" {
            continue;
        }
        let line = e.provenance.start_line;
        evidence.push(EvidenceSource::new(
            &e.provenance.source,
            e.provenance.confidence,
        ));
        if let Some(rest) = e.to_id.strip_prefix("ext:") {
            let module = rest[..rest.rfind('#').unwrap_or(rest.len())].to_string();
            add_line(
                &mut external.entry(module.clone()).or_insert((module, vec![])).1,
                line,
            );
        } else if let Some(spec) = e.to_id.strip_prefix("unresolved:") {
            add_line(
                &mut unresolved
                    .entry(spec.to_string())
                    .or_insert((spec.to_string(), vec![]))
                    .1,
                line,
            );
        } else {
            let to = file_of_module(&e.to_id).to_string();
            let entry = internal.entry(to.clone()).or_insert(DepEdge {
                file: to,
                lines: vec![],
                source: e.provenance.source.clone(),
                confidence: e.provenance.confidence,
            });
            add_line(&mut entry.lines, line);
        }
    }
    let mut dependents: BTreeMap<String, DepEdge> = BTreeMap::new();
    for e in ctx.store.edges_to(&module_id(&file), None)? {
        if e.kind != "imports" {
            continue;
        }
        let from = file_of_module(&e.from_id).to_string();
        evidence.push(EvidenceSource::new(
            &e.provenance.source,
            e.provenance.confidence,
        ));
        let entry = dependents.entry(from.clone()).or_insert(DepEdge {
            file: from,
            lines: vec![],
            source: e.provenance.source.clone(),
            confidence: e.provenance.confidence,
        });
        add_line(&mut entry.lines, e.provenance.start_line);
    }
    let (imports, external, unresolved, dependents) = (
        sorted(&internal),
        sorted(&external),
        sorted(&unresolved),
        sorted(&dependents),
    );
    let edge_line = |d: &DepEdge| {
        format!(
            "{}  at {} [{} {}]",
            d.file,
            at(&d.lines),
            d.source,
            js::number_to_string(d.confidence)
        )
    };
    let mut sections = vec![
        Section {
            title: format!("Imports ({})", imports.len()),
            priority: 2,
            lines: if imports.is_empty() {
                vec!["none in the project".into()]
            } else {
                imports.iter().map(&edge_line).collect()
            },
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        }
        .items(&["imports"], 0, 0..imports.len()),
        Section {
            title: format!("External ({})", external.len()),
            priority: 1,
            lines: if external.is_empty() {
                vec!["none".into()]
            } else {
                external
                    .iter()
                    .map(|d| format!("{}  at {}", d.0, at(&d.1)))
                    .collect()
            },
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        }
        .items(&["external"], 0, 0..external.len()),
    ];
    if !unresolved.is_empty() {
        sections.push(
            Section::new(
                format!("Unresolved ({})", unresolved.len()),
                unresolved
                    .iter()
                    .map(|d| format!("{}  at {}", d.0, at(&d.1)))
                    .collect(),
            )
            .items(&["unresolved"], 0, 0..unresolved.len()),
        );
    }
    sections.push(
        Section {
            title: format!("Dependents ({})", dependents.len()),
            priority: 2,
            lines: if dependents.is_empty() {
                vec!["no project file imports it".into()]
            } else {
                dependents.iter().map(&edge_line).collect()
            },
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        }
        .items(&["dependents"], 0, 0..dependents.len()),
    );
    let mut next = vec![NextStep::new(
        "outline",
        vec![("file", Value::str(file.clone()))],
    )];
    for d in dependents.iter().take(2).chain(imports.iter().take(2)) {
        next.push(NextStep::new(
            "deps",
            vec![("file", Value::str(d.file.clone()))],
        ));
    }
    let ts = fact.language == "typescript" || fact.language == "javascript";
    let pair = |v: &[(String, Vec<i64>)], key: &'static str| {
        Value::Array(
            v.iter()
                .map(|d| obj(vec![(key, Value::str(d.0.clone())), ("lines", nums(&d.1))]))
                .collect(),
        )
    };
    let data = obj(vec![
        ("file", Value::str(file.clone())),
        ("language", Value::str(fact.language.clone())),
        (
            "imports",
            Value::Array(imports.iter().map(dep_js).collect()),
        ),
        ("external", pair(&external, "module")),
        ("unresolved", pair(&unresolved, "specifier")),
        (
            "dependents",
            Value::Array(dependents.iter().map(dep_js).collect()),
        ),
    ]);
    Ok(Packet {
        title: format!("deps of {file} ({})", fact.language),
        sections,
        evidence,
        caveats: if ts {
            vec![]
        } else {
            vec!["imports of syntax-level languages are resolved from their literal paths".into()]
        },
        next,
        data,
    })
}
