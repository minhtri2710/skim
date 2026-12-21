//! Outline of any workspace file (src/nav/outline.ts): symbols of indexed code, markdown headings, YAML/JSON keys to
//! depth 2, or the first lines of other text.

use super::context::{NavContext, symbol_evidence};
use super::doc::{is_keyed, is_markdown, key_outline, markdown_headings};
use super::files::workspace_files;
use crate::cite::{Text, citation};
use crate::error::{Result, target};
use crate::slice::target::{display_target, normalize_file};
use skim_core::js::Value;
use skim_core::model::{EffectFact, SymbolFact};
use skim_core::output::packet::{Citation, NextStep, Packet, Section, obj};

/// Lines of a file without structure shown by outline.
const RAW_OUTLINE_LINES: usize = 40;

pub fn effect_text(e: &EffectFact) -> String {
    format!(
        "{} {} {}{}",
        e.kind,
        e.operation,
        e.target,
        if e.idempotent { " (idempotent)" } else { "" }
    )
}

fn num(n: usize) -> Value {
    Value::Number(n as f64)
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

/// Verified text of a workspace file for read commands; a target error for files outside the workspace, binary or too
/// large.
pub fn workspace_text(ctx: &NavContext, file: &str) -> Result<std::rc::Rc<Text>> {
    if !workspace_files(ctx.workspace)?.iter().any(|f| f == file) {
        return target(format!(
            "\"{file}\" is not a file of the workspace (missing, ignored by git, or excluded in .skim-rules.yaml)"
        ));
    }
    match ctx.sources.text(file)? {
        Some(t) => Ok(t),
        None => target(format!("\"{file}\" is binary or larger than 1 MB")),
    }
}

struct CodeEntry {
    target: String,
    kind: String,
    exported: bool,
    lines: String,
    depth: usize,
    signature: String,
    entry_points: Vec<String>,
    effects: Vec<String>,
}

fn code_outline(ctx: &NavContext, file: &str, all: &[SymbolFact]) -> Result<Packet> {
    let mut stack: Vec<&SymbolFact> = Vec::new();
    let mut symbols: Vec<CodeEntry> = Vec::new();
    for s in all {
        if s.kind == "module" {
            continue;
        }
        while stack
            .last()
            .is_some_and(|t| t.range.end_line < s.range.start_line)
        {
            stack.pop();
        }
        let depth = stack.len();
        stack.push(s);
        symbols.push(CodeEntry {
            target: display_target(&s.id),
            kind: s.kind.clone(),
            exported: s.exported,
            lines: format!("{}-{}", s.range.start_line, s.range.end_line),
            depth,
            signature: s.signature.clone(),
            entry_points: ctx
                .graph
                .entry_points_of(&s.id)?
                .iter()
                .map(|e| format!("{} {}", e.kind, e.detail))
                .collect(),
            effects: ctx
                .graph
                .effects_of(&s.id)?
                .iter()
                .map(effect_text)
                .collect(),
        });
    }
    let lines: Vec<String> = symbols
        .iter()
        .map(|s| {
            let marks: Vec<String> = s
                .entry_points
                .iter()
                .map(|e| format!("entry: {e}"))
                .chain(s.effects.iter().map(|e| format!("effect: {e}")))
                .collect();
            format!(
                "{}{}  [{}{}] lines {}{}{}",
                "  ".repeat(s.depth),
                s.target,
                s.kind,
                if s.exported { ", exported" } else { "" },
                s.lines,
                if s.signature.is_empty() {
                    String::new()
                } else {
                    format!("  {}", s.signature)
                },
                if marks.is_empty() {
                    String::new()
                } else {
                    format!("  {{{}}}", marks.join("; "))
                }
            )
        })
        .collect();
    let first_fn = symbols
        .iter()
        .find(|s| s.kind != "variable" && s.kind != "class")
        .or(symbols.first());
    let data = obj(vec![
        ("file", Value::str(file)),
        ("format", Value::str("code")),
        (
            "symbols",
            Value::Array(
                symbols
                    .iter()
                    .map(|s| {
                        obj(vec![
                            ("target", Value::str(s.target.clone())),
                            ("kind", Value::str(s.kind.clone())),
                            ("exported", Value::Bool(s.exported)),
                            ("lines", Value::str(s.lines.clone())),
                            ("depth", num(s.depth)),
                            ("signature", Value::str(s.signature.clone())),
                            ("entryPoints", strs(&s.entry_points)),
                            ("effects", strs(&s.effects)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ]);
    Ok(Packet {
        title: format!("outline of {file}"),
        sections: vec![
            Section::new(
                format!("Symbols ({})", symbols.len()),
                if lines.is_empty() {
                    vec!["no symbols besides top-level statements".into()]
                } else {
                    lines
                },
            )
            .items(&["symbols"], 0, 0..symbols.len()),
        ],
        evidence: vec![symbol_evidence(file)],
        caveats: vec![],
        next: vec![match first_fn {
            Some(f) => NextStep::new("context", vec![("target", Value::str(f.target.clone()))]),
            None => NextStep::new("context", vec![("target", Value::str(format!("{file}:1")))]),
        }],
        data,
    })
}

pub fn outline(ctx: &NavContext, file_text: &str) -> Result<Packet> {
    let file = normalize_file(file_text, ctx.workspace);
    let symbols = ctx.store.list_symbols(Some(&file))?;
    if !symbols.is_empty() {
        return code_outline(ctx, &file, &symbols);
    }
    let text = workspace_text(ctx, &file)?;
    let lines = text.content_lines();
    if is_markdown(&file) {
        let headings = markdown_headings(lines);
        let rows: Vec<(String, usize, String, String)> = headings
            .iter()
            .map(|h| {
                (
                    format!("{file}:{}", h.text),
                    h.level,
                    h.text.clone(),
                    format!("{}-{}", h.line, h.end_line),
                )
            })
            .collect();
        let section_lines = if rows.is_empty() {
            vec!["no headings".to_string()]
        } else {
            rows.iter()
                .map(|(_, level, text, l)| {
                    format!(
                        "{}{} {text}  lines {l}",
                        "  ".repeat(level - 1),
                        "#".repeat(*level)
                    )
                })
                .collect()
        };
        return Ok(Packet {
            title: format!("outline of {file}"),
            sections: vec![
                Section::new(format!("Headings ({})", rows.len()), section_lines).items(
                    &["headings"],
                    0,
                    0..rows.len(),
                ),
            ],
            evidence: vec![],
            caveats: vec![],
            next: vec![NextStep::new(
                "show",
                vec![(
                    "targets",
                    Value::str(rows.first().map_or(file.clone(), |r| r.0.clone())),
                )],
            )],
            data: obj(vec![
                ("file", Value::str(file.clone())),
                ("format", Value::str("markdown")),
                (
                    "headings",
                    Value::Array(
                        rows.iter()
                            .map(|(t, level, text, l)| {
                                obj(vec![
                                    ("target", Value::str(t.clone())),
                                    ("level", num(*level)),
                                    ("text", Value::str(text.clone())),
                                    ("lines", Value::str(l.clone())),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]),
        });
    }
    if is_keyed(&file)
        && let Some(keys) = key_outline(&lines.join("\n"), 2)
    {
        let entries: Vec<(String, String, usize, String, String)> = keys
            .iter()
            .map(|k| {
                (
                    format!("{file}:{}", k.path),
                    k.path.clone(),
                    k.depth,
                    format!("{}-{}", k.line, k.end_line),
                    k.summary.clone(),
                )
            })
            .collect();
        let section_lines = if entries.is_empty() {
            vec!["no keys".to_string()]
        } else {
            entries
                .iter()
                .map(|(_, path, depth, l, v)| {
                    format!("{}{path}: {v}  lines {l}", "  ".repeat(*depth))
                })
                .collect()
        };
        return Ok(Packet {
            title: format!("outline of {file}"),
            sections: vec![
                Section::new(format!("Keys ({})", entries.len()), section_lines).items(
                    &["keys"],
                    0,
                    0..entries.len(),
                ),
            ],
            evidence: vec![],
            caveats: vec![],
            next: vec![NextStep::new(
                "show",
                vec![(
                    "targets",
                    Value::str(entries.first().map_or(file.clone(), |e| e.0.clone())),
                )],
            )],
            data: obj(vec![
                ("file", Value::str(file.clone())),
                ("format", Value::str("keys")),
                (
                    "keys",
                    Value::Array(
                        entries
                            .iter()
                            .map(|(t, p, d, l, v)| {
                                obj(vec![
                                    ("target", Value::str(t.clone())),
                                    ("path", Value::str(p.clone())),
                                    ("depth", num(*d)),
                                    ("lines", Value::str(l.clone())),
                                    ("value", Value::str(v.clone())),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]),
        });
    }
    let shown = lines.len().min(RAW_OUTLINE_LINES);
    Ok(Packet {
        title: format!("outline of {file}"),
        sections: vec![Section::cited(
            format!("First {shown} of {} lines", lines.len()),
            citation(&file, &text, 1, shown),
            Citation::aligned,
        )],
        evidence: vec![],
        caveats: vec![if is_keyed(&file) {
            "the file does not parse as YAML/JSON: raw lines shown".into()
        } else {
            "no structure known for this file type: raw lines shown".into()
        }],
        next: if lines.len() > shown {
            vec![NextStep::new(
                "show",
                vec![(
                    "targets",
                    Value::String(format!(
                        "{file}:{}-{}",
                        shown + 1,
                        lines.len().min(shown + 200)
                    )),
                )],
            )]
        } else {
            vec![]
        },
        data: obj(vec![
            ("file", Value::str(file.clone())),
            ("format", Value::str("text")),
            ("lines", num(lines.len())),
            ("shown", num(shown)),
        ]),
    })
}
