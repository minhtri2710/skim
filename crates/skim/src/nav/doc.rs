//! Markdown headings and YAML/JSON keys of a file (src/nav/doc.ts).

use crate::js;
use crate::yaml::{self, Kind, Node, Options};

#[derive(Clone, Debug)]
pub struct Heading {
    pub level: usize,
    pub text: String,
    /// 1-based line of the heading.
    pub line: usize,
    /// Last line of the section: up to the next heading of the same or a higher level.
    pub end_line: usize,
}

pub fn is_markdown(file: &str) -> bool {
    crate::re!(r"\.(md|markdown|mdx)$", "i").test(file)
}

pub fn is_keyed(file: &str) -> bool {
    crate::re!(r"\.(ya?ml|json)$", "i").test(file)
}

/// ATX and setext headings outside fenced code blocks and front matter.
pub fn markdown_headings(lines: &[String]) -> Vec<Heading> {
    struct Found {
        level: usize,
        text: String,
        line: usize,
    }
    let mut found: Vec<Found> = Vec::new();
    let mut i = 0;
    if lines.first().is_some_and(|l| js::trim(l) == "---") {
        let end = lines
            .iter()
            .enumerate()
            .position(|(j, l)| j > 0 && crate::re!(r"^(---|\.\.\.)\s*$").test(l));
        if let Some(e) = end.filter(|e| *e > 0) {
            i = e + 1;
        }
    }
    let mut fence: Option<(char, usize)> = None;
    while i < lines.len() {
        let line = &lines[i];
        let f = crate::re!(r"^\s{0,3}(`{3,}|~{3,})")
            .exec(line)
            .and_then(|m| m.get(1));
        if let Some((ch, len)) = fence {
            if let Some(f) = &f
                && f.starts_with(ch)
                && js::utf16_len(f) >= len
                && js::trim(line) == f
            {
                fence = None;
            }
            i += 1;
            continue;
        }
        if let Some(f) = f {
            fence = Some((f.chars().next().expect("fence char"), js::utf16_len(&f)));
            i += 1;
            continue;
        }
        if let Some(m) = crate::re!(r"^\s{0,3}(#{1,6})(?:\s+(.*?))?\s*$").exec(line) {
            let text = crate::re!(r"\s+#+$").replace_first(&m.get(2).unwrap_or_default(), "");
            found.push(Found {
                level: js::utf16_len(&m.get(1).unwrap_or_default()),
                text: js::trim(&text).to_string(),
                line: i + 1,
            });
            i += 1;
            continue;
        }
        if i > 0 {
            let prev = &lines[i - 1];
            if crate::re!(r"^\s{0,3}(=+|-+)\s*$").test(line)
                && !js::trim(prev).is_empty()
                && found.last().map(|f| f.line) != Some(i)
                && !crate::re!(r"^\s{0,3}(#|>|[-*+]\s|\d+\.\s)").test(prev)
            {
                found.push(Found {
                    level: if line.contains('=') { 1 } else { 2 },
                    text: js::trim(prev).to_string(),
                    line: i,
                });
            }
        }
        i += 1;
    }
    let mut out = Vec::new();
    for (k, h) in found.iter().enumerate() {
        let next = found[k + 1..].iter().find(|o| o.level <= h.level);
        let mut end_line = next.map_or(lines.len(), |n| n.line - 1);
        while end_line > h.line && js::trim(&lines[end_line - 1]).is_empty() {
            end_line -= 1;
        }
        out.push(Heading {
            level: h.level,
            text: h.text.clone(),
            line: h.line,
            end_line,
        });
    }
    out
}

/// GitHub-style anchor of a heading: lowercase, punctuation dropped, spaces to dashes.
pub fn heading_slug(text: &str) -> String {
    let lower = js::to_lower(text);
    let kept = crate::re!(r"[^\p{L}\p{N}\s_-]", "u").replace_all(&lower, "");
    crate::re!(r"\s+").replace_all(js::trim(&kept), "-")
}

#[derive(Clone, Debug)]
pub struct KeyEntry {
    /// Dotted key path; prefixed with "[n]" when the file holds several YAML documents.
    pub path: String,
    pub depth: usize,
    pub line: usize,
    pub end_line: usize,
    /// Scalar value, "{n keys}" or "[n items]".
    pub summary: String,
}

const MAX_VALUE: usize = 60;

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn scalar_text(v: &yaml::SVal) -> String {
    match v {
        yaml::SVal::Null => "null".into(),
        yaml::SVal::Bool(b) => b.to_string(),
        yaml::SVal::Num(n) => js::number_to_string(*n),
        yaml::SVal::Str(s) => s.clone(),
        yaml::SVal::Bytes(b) => js::utf8_lossy(b),
        yaml::SVal::Date(t) => js::date_to_string(*t),
        yaml::SVal::Merge => "Symbol(<<)".into(),
    }
}

fn summary(node: Option<&Node>) -> String {
    match node.map(|n| &n.kind) {
        Some(Kind::Map { items, .. }) => format!("{{{}}}", plural(items.len(), "key")),
        Some(Kind::Seq { items, .. }) => format!("[{}]", plural(items.len(), "item")),
        Some(Kind::Scalar(s)) => {
            let v = scalar_text(&s.value);
            if js::utf16_len(&v) > MAX_VALUE {
                format!("{}...", js::slice_utf16(&v, 0, MAX_VALUE))
            } else {
                v
            }
        }
        _ => String::new(),
    }
}

/// Keys of a YAML or JSON file to max_depth levels with their line ranges; None when the file does not parse.
pub fn key_outline(text: &str, max_depth: usize) -> Option<Vec<KeyEntry>> {
    let parsed = yaml::parse_all_documents(text, Options::default());
    if parsed.docs.iter().any(|d| !d.errors.is_empty()) {
        return None;
    }
    let line_of = |offset: usize| parsed.lines.line_pos(offset).line;
    fn walk(
        node: Option<&Node>,
        prefix: &str,
        depth: usize,
        max_depth: usize,
        line_of: &dyn Fn(usize) -> usize,
        out: &mut Vec<KeyEntry>,
    ) {
        let Some(Node {
            kind: Kind::Map { items, .. },
            ..
        }) = node
        else {
            return;
        };
        if depth >= max_depth {
            return;
        }
        for pair in items {
            let Some(key_node) = &pair.key else { continue };
            let key = match &key_node.kind {
                Kind::Scalar(s) => scalar_text(&s.value),
                _ => "[object Object]".to_string(),
            };
            let key_range = key_node.range;
            let end = pair.value.as_ref().map_or(key_range[1], |v| v.range[1]);
            let path = if prefix.is_empty() {
                key
            } else {
                format!("{prefix}.{key}")
            };
            let end_line = line_of(key_range[0].max(end.saturating_sub(1)));
            out.push(KeyEntry {
                path: path.clone(),
                depth,
                line: line_of(key_range[0]),
                end_line,
                summary: summary(pair.value.as_ref()),
            });
            walk(
                pair.value.as_ref(),
                &path,
                depth + 1,
                max_depth,
                line_of,
                out,
            );
        }
    }
    let mut out = Vec::new();
    for (i, d) in parsed.docs.iter().enumerate() {
        let prefix = if parsed.docs.len() > 1 {
            format!("[{i}]")
        } else {
            String::new()
        };
        walk(
            d.contents.as_ref(),
            &prefix,
            0,
            max_depth,
            &line_of,
            &mut out,
        );
    }
    Some(out)
}
