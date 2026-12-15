//! The one user-facing target syntax (src/slice/target.ts): "<relpath>:<qualifiedName>", "<relpath>:<line>" or
//! "<relpath>:<start>-<end>". Internal ids are "<relpath>#<qualifiedName>"; every output prints targets through
//! display_target so they can be pasted back verbatim.

use crate::error::{Result, target};
use crate::js;
use crate::model::{SymbolFact, module_id, symbol_id};
use crate::npath;
use crate::store::Store;
use crate::workspace::Workspace;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lines {
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedTarget {
    pub file: String,
    pub name: Option<String>,
    pub lines: Option<Lines>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTarget {
    pub symbol: SymbolFact,
    /// Present when the target named lines rather than a symbol.
    pub lines: Option<Lines>,
}

const TARGET_HINT: &str =
    "expected <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>";

pub fn display_target(id: &str) -> String {
    if id.starts_with("ext:") || id.starts_with("unresolved:") {
        return id.to_string();
    }
    match id.find('#') {
        None => id.to_string(),
        Some(i) => format!("{}:{}", &id[..i], &id[i + 1..]),
    }
}

pub fn line_target(file: &str, start: i64, end: i64) -> String {
    if end == start {
        format!("{file}:{start}")
    } else {
        format!("{file}:{start}-{end}")
    }
}

/// Logical path of a file argument: absolute paths map through the workspace projects; relative ones are logical
/// already.
pub fn normalize_file(file: &str, ws: &Workspace) -> String {
    let rel = if npath::is_absolute(file) {
        ws.from_absolute(file)
            .unwrap_or_else(|| npath::relative(&ws.root, file))
    } else {
        file.to_string()
    };
    crate::re!(r"^(\.\/)+").replace_first(&rel, "")
}

pub fn parse_target(text: &str, ws: &Workspace) -> Result<ParsedTarget> {
    let i = match text.rfind(':') {
        Some(i) if i > 0 && i != text.len() - 1 => i,
        _ => return target(format!("invalid target \"{text}\": {TARGET_HINT}")),
    };
    let file = normalize_file(&text[..i], ws);
    let rest = &text[i + 1..];
    let Some(m) = crate::re!(r"^(\d+)(?:-(\d+))?$").exec(rest) else {
        return Ok(ParsedTarget {
            file,
            name: Some(rest.to_string()),
            lines: None,
        });
    };
    let num = |s: String| s.parse::<f64>().unwrap();
    let start = num(m.get(1).unwrap());
    let end = m.get(2).map_or(start, num);
    if start < 1.0 || end < start {
        return target(format!("invalid line range in \"{text}\""));
    }
    Ok(ParsedTarget {
        file,
        name: None,
        lines: Some(Lines { start, end }),
    })
}

/// Case-insensitive Levenshtein distance over UTF-16 code units.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let x: Vec<u16> = js::to_lower(a).encode_utf16().collect();
    let y: Vec<u16> = js::to_lower(b).encode_utf16().collect();
    let mut prev: Vec<usize> = (0..=y.len()).collect();
    for i in 1..=x.len() {
        let mut cur = vec![i];
        for j in 1..=y.len() {
            cur.push(
                (prev[j] + 1)
                    .min(cur[j - 1] + 1)
                    .min(prev[j - 1] + usize::from(x[i - 1] != y[j - 1])),
            );
        }
        prev = cur;
    }
    prev[y.len()]
}

fn line(n: f64) -> i64 {
    n as i64
}

/// The symbol a target names. Reads the named symbol or the innermost one around the lines, and the file's module
/// (every indexed source file has one); only a name that does not resolve reads the file's symbols, for candidates.
pub fn resolve_target(store: &Store, ws: &Workspace, text: &str) -> Result<ResolvedTarget> {
    let parsed = parse_target(text, ws)?;
    if let Some(lines) = parsed.lines {
        if let Some(best) = store.symbol_at(&parsed.file, line(lines.start), line(lines.end))? {
            return Ok(ResolvedTarget {
                symbol: best,
                lines: Some(lines),
            });
        }
        let Some(module) = store.get_symbol(&module_id(&parsed.file))? else {
            return target(format!("\"{}\" is not an indexed source file", parsed.file));
        };
        return target(format!(
            "lines {}-{} are outside {} ({} lines)",
            js::number_to_string(lines.start),
            js::number_to_string(lines.end),
            parsed.file,
            module.range.end_line
        ));
    }
    let name = parsed.name.unwrap();
    if let Some(symbol) = store.get_symbol(&symbol_id(&parsed.file, &name))? {
        return Ok(ResolvedTarget {
            symbol,
            lines: None,
        });
    }
    let symbols = store.list_symbols(Some(&parsed.file))?;
    if symbols.is_empty() {
        return target(format!("\"{}\" is not an indexed source file", parsed.file));
    }
    let qualified = |s: &SymbolFact| s.id[s.id.find('#').map_or(0, |i| i + 1)..].to_string();
    let mut ranked: Vec<(usize, &SymbolFact)> = symbols
        .iter()
        .filter(|s| s.kind != "module")
        .map(|s| {
            (
                edit_distance(&name, &qualified(s)).min(edit_distance(&name, &s.name)),
                s,
            )
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| js::cmp_utf16(&a.1.id, &b.1.id)));
    let list: Vec<String> = ranked
        .iter()
        .take(5)
        .map(|(_, s)| display_target(&s.id))
        .collect();
    let candidates = if list.is_empty() {
        String::new()
    } else {
        format!("; candidates: {}", list.join(", "))
    };
    target(format!(
        "no symbol \"{name}\" in {}{candidates}",
        parsed.file
    ))
}
