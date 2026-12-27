//! Every indexed reference to a symbol (src/refs/refs.ts).

use crate::error::{Result, target};
use crate::lang::occurrences::is_ref_language;
use crate::lang::{is_typescript_family, language_of};
use crate::lsp::{LSP_CONFIDENCE, lsp_references};
use crate::nav::context::{NavContext, symbol_evidence};
use crate::slice::claims::maybe;
use crate::slice::target::{display_target, resolve_target};
use skim_core::js::{self, Value};
use skim_core::model::{REF_KINDS, RefFact, SymbolFact};
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};

/// Caveat for languages whose references are only resolved calls.
const CALLS_ONLY: &str = "references in this language are resolved calls only: reads, writes and type names are indexed for TS/JS, Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart and C/C++";

#[derive(Clone)]
struct RefHit {
    file: String,
    line: i64,
    col: i64,
    kind: String,
    /// The symbol containing the reference.
    from: String,
    /// The member it names when that is a base member the target overrides (a call through an interface).
    via: Option<String>,
    /// For a read of a function: the route or queue it registers the function for at that line, or None for a function
    /// value read elsewhere (stored or passed: calls through it are not in the graph).
    registers: Option<Option<String>>,
    source: String,
    confidence: f64,
    text: String,
}

impl RefHit {
    fn to_js(&self) -> Value {
        obj(vec![
            ("file", Value::str(self.file.clone())),
            ("line", Value::Number(self.line as f64)),
            ("col", Value::Number(self.col as f64)),
            ("kind", Value::str(self.kind.clone())),
            ("from", Value::str(self.from.clone())),
            ("via", self.via.clone().map_or(Value::Null, Value::String)),
            (
                "role",
                match &self.registers {
                    None => Value::Null,
                    Some(Some(_)) => Value::str("registration"),
                    Some(None) => Value::str("function value"),
                },
            ),
            (
                "registers",
                self.registers
                    .clone()
                    .flatten()
                    .map_or(Value::Null, Value::String),
            ),
            ("source", Value::str(self.source.clone())),
            ("confidence", Value::Number(self.confidence)),
            ("text", Value::str(self.text.clone())),
        ])
    }
}

/// Valid values of the kind filter: the reference kinds and "all".
pub fn is_ref_filter(kind: &str) -> bool {
    kind == "all" || REF_KINDS.contains(&kind)
}

/// Raw line n (1-based) of a workspace file, verified; "" past its end or for a file that is not text.
fn raw_line(ctx: &NavContext, file: &str, n: i64) -> Result<String> {
    Ok(match ctx.sources.text(file)? {
        Some(t) if n >= 1 => t.lines.get(n as usize - 1).cloned().unwrap_or_default(),
        _ => String::new(),
    })
}

/// The trimmed text of line n, as a reference shows it.
fn line_text(ctx: &NavContext, file: &str, n: i64) -> Result<String> {
    Ok(js::slice_utf16(js::trim(&raw_line(ctx, file, n)?), 0, 160))
}

/// 0-based position of a symbol's name in its declaration, for a language server.
fn name_position(lines: &[String], symbol: &SymbolFact) -> Option<(i64, i64)> {
    let escaped = skim_core::re!(r"[$()*+.?\[\\\]^{|}]").replace_with(&symbol.name, |m| {
        format!("\\{}", m.get(0).unwrap_or_default())
    });
    let word = skim_core::jsre::JsRegex::new(&format!("\\b{escaped}\\b"), "").ok()?;
    let mut l = symbol.range.start_line - 1;
    while (l as usize) < lines.len().min(symbol.range.end_line as usize) {
        let from = if l == symbol.range.start_line - 1 {
            symbol.range.start_col - 1
        } else {
            0
        };
        let rest = js::slice_utf16(&lines[l as usize], from.max(0) as usize, usize::MAX);
        if let Some(m) = word.exec(&rest) {
            return Some((l, from + m.start() as i64));
        }
        l += 1;
    }
    None
}

fn int(v: &Value) -> i64 {
    v.as_f64().unwrap_or(0.0) as i64
}

pub fn refs(ctx: &NavContext, target_text: &str, kind: &str) -> Result<Packet> {
    let symbol = resolve_target(ctx.store, ctx.workspace, target_text)?.symbol;
    if symbol.kind == "module" {
        return target(format!(
            "\"{target_text}\" names a file; use skim deps <file> for the files that import it"
        ));
    }
    let tgt = display_target(&symbol.id);
    let mut own: Vec<(RefFact, Option<String>)> = ctx
        .store
        .refs_to(&symbol.id)?
        .into_iter()
        .map(|r| (r, None))
        .collect();
    for base in ctx.graph.bases_of(&symbol.id)? {
        for r in ctx
            .store
            .refs_to(&base)?
            .into_iter()
            .filter(|r| r.kind == "call")
        {
            own.push((r, Some(display_target(&base))));
        }
    }
    // registration sites: a route or queue edge to the symbol from the reading symbol, on the read's line
    let registrations: Vec<(String, i64, String)> = ctx
        .store
        .edges_to(&symbol.id, Some(crate::slice::graph::REGISTRATION_KINDS))?
        .into_iter()
        .map(|e| (e.from_id, e.provenance.start_line, e.provenance.detail))
        .collect();
    let callable = matches!(symbol.kind.as_str(), "function" | "method");
    let role = |r: &RefFact| -> Option<Option<String>> {
        (callable && r.kind == "read").then(|| {
            registrations
                .iter()
                .find(|(from, line, _)| *from == r.from_id && *line == r.range.start_line)
                .map(|(_, _, detail)| detail.clone())
        })
    };
    let mut hits: Vec<(String, RefHit)> = Vec::new();
    for (r, via) in own {
        let h = RefHit {
            file: r.provenance.file.clone(),
            line: r.range.start_line,
            col: r.range.start_col,
            kind: r.kind.clone(),
            from: display_target(&r.from_id),
            confidence: if via.is_none() {
                r.provenance.confidence
            } else {
                r.provenance.confidence.min(0.7)
            },
            via,
            registers: role(&r),
            source: r.provenance.source.clone(),
            text: line_text(ctx, &r.provenance.file, r.range.start_line)?,
        };
        let key = format!("{}:{}:{}", h.file, h.line, h.col);
        if !hits.iter().any(|(k, _)| *k == key) {
            hits.push((key, h));
        }
    }

    let mut caveats = vec![STATIC_CAVEAT.to_string()];
    let lang = language_of(&symbol.file);
    if !is_typescript_family(lang) && !lang.is_some_and(is_ref_language) {
        caveats.push(CALLS_ONLY.to_string());
    }
    let lsp = ctx.workspace.config.get("lsp");
    let lsp_on = matches!(
        lsp.as_object().and_then(|o| o.get("enabled")),
        Some(Value::Bool(true))
    );
    if let (true, Some(name), false) = (lsp_on, lang, is_typescript_family(lang)) {
        let wp = ctx.workspace.project_of(&symbol.file);
        let abs = ctx.workspace.abs_path(&symbol.file)?;
        let text = ctx.sources.indexed(&symbol.file)?;
        if let (Some(wp), Some((al, ac))) = (wp, name_position(&text.lines, &symbol)) {
            let answer = lsp_references(
                lsp,
                name,
                &wp.root,
                &abs,
                &|p| ctx.workspace.from_absolute(p),
                al,
                ac,
            )?;
            caveats.extend(answer.caveats);
            for (file, line, character) in answer.locations {
                let (line, character) = (int(&line), int(&character));
                let key = format!("{file}:{}:{}", line + 1, character + 1);
                if let Some(i) = hits.iter().position(|(k, _)| *k == key) {
                    let existing = &mut hits[i].1;
                    existing.source = "lsp".into();
                    existing.confidence = existing.confidence.max(LSP_CONFIDENCE);
                    continue;
                }
                let from = ctx
                    .store
                    .list_symbols(Some(&file))?
                    .into_iter()
                    .rfind(|s| s.range.start_line <= line + 1 && line < s.range.end_line);
                let after = line_text(ctx, &file, line + 1)?;
                let raw = raw_line(ctx, &file, line + 1)?;
                let rest = js::slice_utf16(
                    &raw,
                    character as usize + js::utf16_len(&symbol.name),
                    usize::MAX,
                );
                hits.push((
                    key,
                    RefHit {
                        file: file.clone(),
                        line: line + 1,
                        col: character + 1,
                        kind: if skim_core::re!(r"^\s*\(").test(&rest) {
                            "call".into()
                        } else {
                            "read".into()
                        },
                        from: from.map_or(file.clone(), |f| display_target(&f.id)),
                        via: None,
                        registers: None,
                        source: "lsp".into(),
                        confidence: LSP_CONFIDENCE,
                        text: after,
                    },
                ));
            }
        }
    }

    let mut all: Vec<RefHit> = hits.into_iter().map(|(_, h)| h).collect();
    all.sort_by(|a, b| {
        js::cmp_utf16(&a.file, &b.file)
            .then(a.line.cmp(&b.line))
            .then(a.col.cmp(&b.col))
    });
    let counts: Vec<(&str, usize)> = REF_KINDS
        .iter()
        .map(|k| (*k, all.iter().filter(|h| h.kind == *k).count()))
        .collect();
    let shown: Vec<&RefHit> = all
        .iter()
        .filter(|h| kind == "all" || h.kind == kind)
        .collect();
    let mut by_file: Vec<(String, Vec<&RefHit>)> = Vec::new();
    for h in &shown {
        match by_file.iter_mut().find(|(f, _)| *f == h.file) {
            Some((_, l)) => l.push(h),
            None => by_file.push((h.file.clone(), vec![h])),
        }
    }
    // shown is sorted by file, so each file's hits are one run of the refs array
    let mut first = 0;
    let mut sections: Vec<Section> = by_file
        .iter()
        .map(|(file, list)| {
            let run = first..first + list.len();
            first = run.end;
            Section::new(
                format!("{file} ({})", list.len()),
                list.iter()
                    .map(|h| {
                        format!(
                            "{:>4}:{} [{}{}{}] in {}: {}",
                            h.line,
                            h.col,
                            h.kind,
                            h.via
                                .as_ref()
                                .map_or(String::new(), |v| format!(" via {v}")),
                            match &h.registers {
                                None => String::new(),
                                Some(Some(r)) => format!(", registers {r}"),
                                Some(None) => ", function value".into(),
                            },
                            h.from,
                            h.text
                        )
                    })
                    .collect(),
            )
            .items(&["refs"], 0, run)
        })
        .collect();
    let summary = counts
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| format!("{n} {k}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut evidence = vec![symbol_evidence(&symbol.file)];
    let mut seen: Vec<(String, f64)> = Vec::new();
    for h in &shown {
        if !seen
            .iter()
            .any(|(s, c)| *s == h.source && *c == h.confidence)
        {
            seen.push((h.source.clone(), h.confidence));
            evidence.push(EvidenceSource::new(&h.source, h.confidence));
        }
    }
    if sections.is_empty() {
        sections.push(Section::new(
            "References",
            vec![format!(
                "no {}references in the project",
                if kind == "all" {
                    String::new()
                } else {
                    format!("{kind} ")
                }
            )],
        ));
    }
    let maybe = if matches!(kind, "all" | "call") {
        maybe(ctx.store, &symbol)?
    } else {
        None
    };
    if let Some(line) = &maybe {
        sections.push(Section::new("Not resolved", vec![line.clone()]).require([0]));
    }
    let mut data = vec![
        ("target", Value::str(tgt.clone())),
        ("kind", Value::str(kind)),
        (
            "counts",
            obj(counts
                .iter()
                .map(|(k, n)| (*k, Value::Number(*n as f64)))
                .collect()),
        ),
        (
            "refs",
            Value::Array(shown.iter().map(|h| h.to_js()).collect()),
        ),
    ];
    if let Some(line) = maybe {
        data.push(("notResolved", Value::str(line)));
    }
    Ok(Packet {
        title: format!(
            "references to {tgt}{}: {}{}",
            if kind == "all" {
                String::new()
            } else {
                format!(" ({kind})")
            },
            shown.len(),
            if summary.is_empty() {
                String::new()
            } else {
                format!(" of {summary}")
            }
        ),
        sections,
        evidence,
        caveats,
        next: vec![
            NextStep::new("context", vec![("target", Value::str(tgt.clone()))]),
            NextStep::new(
                "callers",
                vec![("target", Value::str(tgt)), ("depth", Value::Number(2.0))],
            ),
        ],
        data: obj(data),
    })
}
