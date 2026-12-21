//! Reads files, line ranges, symbols, markdown sections and YAML/JSON keys as numbered lines (src/nav/show.ts).

use super::context::{NavContext, symbol_evidence};
use super::doc::{heading_slug, is_keyed, is_markdown, key_outline, markdown_headings};
use super::outline::workspace_text;
use crate::cite::{Text, citation};
use crate::error::{Result, target};
use crate::slice::target::{display_target, line_target, normalize_file, resolve_target};
use skim_core::js::{self, Value};
use skim_core::output::packet::{Citation, EvidenceSource, Item, NextStep, Packet, Section, obj};

/// Lines shown for a whole-file target; longer files continue through a line-range Next step.
const SHOW_FILE_LINES: usize = 200;

#[derive(Clone, Copy)]
pub struct Range {
    pub start: usize,
    pub end: usize,
}

pub struct ShowTarget {
    pub file: String,
    /// Line ranges, a symbol / heading / key name, or nothing for the whole file.
    pub ranges: Option<Vec<Range>>,
    pub name: Option<String>,
}

struct ShownPart {
    target: String,
    file: String,
    start: usize,
    end: usize,
    /// What the range is: lines, symbol <kind>, heading, key.
    kind: String,
}

fn is_range(s: &str) -> bool {
    skim_core::re!(r"^(\d+)(?:-(\d+))?$").test(s)
}

/// Splits on commas outside <...>, so generic selectors such as Map<K, V> stay one piece.
fn split_top_level(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut depth, mut cur) = (0usize, String::new());
    for ch in text.chars() {
        if ch == '<' {
            depth += 1;
        } else if ch == '>' && depth > 0 {
            depth -= 1;
        }
        if ch == ',' && depth == 0 {
            out.push(js::trim(&cur).to_string());
            cur = String::new();
        } else {
            cur.push(ch);
        }
    }
    out.push(js::trim(&cur).to_string());
    out.into_iter().filter(|s| !s.is_empty()).collect()
}

fn parse_range(text: &str, whole: &str) -> Result<Range> {
    let m = skim_core::re!(r"^(\d+)(?:-(\d+))?$")
        .exec(text)
        .expect("a range");
    let start = js::parse_float(&m.get(1).unwrap_or_default());
    let end = m.get(2).map_or(start, |e| js::parse_float(&e));
    if start < 1.0 || end < start {
        return target(format!("invalid line range \"{text}\" in \"{whole}\""));
    }
    Ok(Range {
        start: start as usize,
        end: end as usize,
    })
}

/// "<file>", "<file>:<a-b>[,<c-d>...]", "<file>:<symbol>", "<file.md>:<Heading>", "<file.yaml>:<key.path>", several
/// separated by commas. A bare range after a comma belongs to the file before it.
pub fn parse_show_targets(text: &str, ctx: &NavContext) -> Result<Vec<ShowTarget>> {
    let mut out: Vec<ShowTarget> = Vec::new();
    for piece in split_top_level(text) {
        if is_range(&piece) {
            match out.last_mut().and_then(|p| p.ranges.as_mut()) {
                Some(r) => r.push(parse_range(&piece, text)?),
                None => {
                    return target(format!(
                        "line range \"{piece}\" has no file: write <file>:{piece}"
                    ));
                }
            }
            continue;
        }
        let from = piece.rfind('/').map_or(0, |i| i + 1);
        let colon = piece[from..].find(':').map(|i| i + from);
        match colon {
            Some(c) if c > 0 => {
                let file = normalize_file(&piece[..c], ctx.workspace);
                let rest = &piece[c + 1..];
                if rest.is_empty() {
                    out.push(ShowTarget {
                        file,
                        ranges: None,
                        name: None,
                    });
                } else if is_range(rest) {
                    out.push(ShowTarget {
                        file,
                        ranges: Some(vec![parse_range(rest, text)?]),
                        name: None,
                    });
                } else {
                    out.push(ShowTarget {
                        file,
                        ranges: None,
                        name: Some(rest.to_string()),
                    });
                }
            }
            _ => out.push(ShowTarget {
                file: normalize_file(&piece, ctx.workspace),
                ranges: None,
                name: None,
            }),
        }
    }
    if out.is_empty() {
        return target("no target given");
    }
    Ok(out)
}

pub fn show(ctx: &NavContext, text: &str) -> Result<Packet> {
    let mut sections: Vec<Section> = Vec::new();
    let mut parts: Vec<ShownPart> = Vec::new();
    let mut evidence: Vec<EvidenceSource> = Vec::new();
    let mut caveats: Vec<String> = Vec::new();
    let mut next: Vec<NextStep> = Vec::new();
    let mut add = |p: ShownPart, text: &Text| -> Result<()> {
        let end = p.end.min(text.content_lines().len());
        if p.start > text.content_lines().len() {
            return target(format!(
                "{} is past the end of {} ({} lines)",
                line_target(&p.file, p.start as i64, p.end as i64),
                p.file,
                text.content_lines().len()
            ));
        }
        sections.push(
            Section::cited(
                format!("{} [{}] lines {}-{}", p.target, p.kind, p.start, end),
                citation(&p.file, text, p.start, end),
                Citation::aligned,
            )
            .whole(Item::new(&["parts"], parts.len())),
        );
        parts.push(ShownPart { end, ..p });
        Ok(())
    };
    for t in parse_show_targets(text, ctx)? {
        let text = workspace_text(ctx, &t.file)?;
        let lines = text.content_lines();
        let part = |target: String, start: usize, end: usize, kind: &str| ShownPart {
            target,
            file: t.file.clone(),
            start,
            end,
            kind: kind.into(),
        };
        if let Some(ranges) = &t.ranges {
            for r in ranges {
                add(
                    part(
                        line_target(&t.file, r.start as i64, r.end as i64),
                        r.start,
                        r.end,
                        "lines",
                    ),
                    &text,
                )?;
            }
            next.push(NextStep::new(
                "outline",
                vec![("file", Value::str(t.file.clone()))],
            ));
        } else if let Some(name) = &t.name {
            if is_markdown(&t.file) {
                let want = js::to_lower(name);
                let all = markdown_headings(lines);
                let hits: Vec<_> = all
                    .iter()
                    .filter(|h| js::to_lower(&h.text) == want)
                    .collect();
                let found: Vec<_> = if hits.is_empty() {
                    all.iter()
                        .filter(|h| heading_slug(&h.text) == heading_slug(name))
                        .collect()
                } else {
                    hits
                };
                if found.is_empty() {
                    let listed = if all.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; headings: {}",
                            all.iter()
                                .take(8)
                                .map(|h| h.text.clone())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    return target(format!("no heading \"{name}\" in {}{listed}", t.file));
                }
                for h in found {
                    add(
                        part(
                            format!("{}:{}", t.file, h.text),
                            h.line,
                            h.end_line,
                            "heading",
                        ),
                        &text,
                    )?;
                }
            } else if is_keyed(&t.file) && ctx.store.list_symbols(Some(&t.file))?.is_empty() {
                let keys = key_outline(&lines.join("\n"), usize::MAX).unwrap_or_default();
                let Some(hit) = keys.iter().find(|k| k.path == *name) else {
                    let listed = if keys.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; keys: {}",
                            keys.iter()
                                .filter(|k| k.depth == 0)
                                .take(8)
                                .map(|k| k.path.clone())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    return target(format!("no key \"{name}\" in {}{listed}", t.file));
                };
                add(
                    part(
                        format!("{}:{}", t.file, hit.path),
                        hit.line,
                        hit.end_line,
                        "key",
                    ),
                    &text,
                )?;
            } else {
                let symbol =
                    resolve_target(ctx.store, ctx.workspace, &format!("{}:{name}", t.file))?.symbol;
                let tgt = display_target(&symbol.id);
                add(
                    part(
                        tgt.clone(),
                        symbol.range.start_line as usize,
                        symbol.range.end_line as usize,
                        &format!("symbol {}", symbol.kind),
                    ),
                    &text,
                )?;
                evidence.push(symbol_evidence(&t.file));
                next.push(NextStep::new(
                    "context",
                    vec![("target", Value::String(tgt))],
                ));
            }
        } else {
            let end = lines.len().min(SHOW_FILE_LINES);
            add(part(t.file.clone(), 1, end, "file"), &text)?;
            if lines.len() > end {
                caveats.push(format!("{}: first {end} of {} lines", t.file, lines.len()));
                next.push(NextStep::new(
                    "show",
                    vec![(
                        "targets",
                        Value::String(line_target(
                            &t.file,
                            end as i64 + 1,
                            lines.len().min(end + SHOW_FILE_LINES) as i64,
                        )),
                    )],
                ));
            }
            next.push(NextStep::new(
                "outline",
                vec![("file", Value::str(t.file.clone()))],
            ));
        }
    }
    let title = format!(
        "show {}",
        parts
            .iter()
            .map(|p| p.target.clone())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let data = obj(vec![(
        "parts",
        Value::Array(
            parts
                .iter()
                .map(|p| {
                    obj(vec![
                        ("target", Value::str(p.target.clone())),
                        ("file", Value::str(p.file.clone())),
                        ("start", Value::Number(p.start as f64)),
                        ("end", Value::Number(p.end as f64)),
                        ("kind", Value::str(p.kind.clone())),
                    ])
                })
                .collect(),
        ),
    )]);
    Ok(Packet {
        title,
        sections,
        evidence,
        caveats,
        next,
        data,
    })
}
