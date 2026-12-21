//! Markdown headings and YAML/JSON keys of a file (src/nav/doc.ts).

use skim_core::js;
use skim_core::yaml::{self, Kind, Node};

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
    skim_core::re!(r"\.(md|markdown|mdx)$", "i").test(file)
}

pub fn is_keyed(file: &str) -> bool {
    skim_core::re!(r"\.(ya?ml|json)$", "i").test(file)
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
            .position(|(j, l)| j > 0 && skim_core::re!(r"^(---|\.\.\.)\s*$").test(l));
        if let Some(e) = end.filter(|e| *e > 0) {
            i = e + 1;
        }
    }
    let mut fence: Option<(char, usize)> = None;
    while i < lines.len() {
        let line = &lines[i];
        let f = skim_core::re!(r"^\s{0,3}(`{3,}|~{3,})")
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
        if let Some(m) = skim_core::re!(r"^\s{0,3}(#{1,6})(?:\s+(.*?))?\s*$").exec(line) {
            let text = skim_core::re!(r"\s+#+$").replace_first(&m.get(2).unwrap_or_default(), "");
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
            if skim_core::re!(r"^\s{0,3}(=+|-+)\s*$").test(line)
                && !js::trim(prev).is_empty()
                && found.last().map(|f| f.line) != Some(i)
                && !skim_core::re!(r"^\s{0,3}(#|>|[-*+]\s|\d+\.\s)").test(prev)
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
    let kept = skim_core::re!(r"[^\p{L}\p{N}\s_-]", "u").replace_all(&lower, "");
    skim_core::re!(r"\s+").replace_all(js::trim(&kept), "-")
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

fn summary(node: &Node) -> String {
    match &*node.kind {
        Kind::Map(items) => format!("{{{}}}", plural(items.len(), "key")),
        Kind::Seq(items) => format!("[{}]", plural(items.len(), "item")),
        Kind::Scalar(s) => {
            let v = js::to_display(s);
            if js::utf16_len(&v) > MAX_VALUE {
                format!("{}...", js::slice_utf16(&v, 0, MAX_VALUE))
            } else {
                v
            }
        }
    }
}

/// Keys of a YAML or JSON file with inclusive line ranges; None on invalid input.
pub fn key_outline(text: &str, max_depth: usize) -> Option<Vec<KeyEntry>> {
    fn walk(node: &Node, prefix: &str, depth: usize, max_depth: usize, out: &mut Vec<KeyEntry>) {
        if depth >= max_depth {
            return;
        }
        for (k, v) in node.entries() {
            let key = k
                .scalar()
                .map(js::to_display)
                .unwrap_or_else(|| "[object Object]".into());
            let path = if prefix.is_empty() {
                key
            } else {
                format!("{prefix}.{key}")
            };
            out.push(KeyEntry {
                path: path.clone(),
                depth,
                line: k.line,
                end_line: v.end_line.max(k.line),
                summary: summary(v),
            });
            walk(v, &path, depth + 1, max_depth, out);
        }
    }
    let docs = yaml::documents(text).ok()?;
    let mut out = Vec::new();
    for (i, d) in docs.iter().enumerate() {
        let prefix = if docs.len() > 1 {
            format!("[{i}]")
        } else {
            String::new()
        };
        walk(d, &prefix, 0, max_depth, &mut out);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_exclude_siblings_and_trailing_comments() {
        let src = "🦀:\r\n  a: |-\r\n    first\r\n    second\r\n  b: [one,\r\n    two]\r\n# end\r\n---\r\nz: true\r\n";
        let outline = key_outline(src, 2).unwrap();
        let rows: Vec<_> = outline
            .iter()
            .map(|k| (k.path.as_str(), k.line, k.end_line, k.summary.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("[0].🦀", 1, 6, "{2 keys}"),
                ("[0].🦀.a", 2, 4, "first\nsecond"),
                ("[0].🦀.b", 5, 6, "[2 items]"),
                ("[1].z", 9, 9, "true")
            ]
        );
        assert!(key_outline("a: 1\na: 2", 2).is_none());
    }
}
