//! Kotlin string templates the grammar leaves as text: tree-sitter-kotlin-ng parses `"$name"` in an ordinary string
//! as a lone `$` string_content followed by the text `name...`, with no interpolation node (`${expr}` and raw strings
//! are native nodes). The grammar already lexes `\$` and `\\` as escape sequences, so a lone `$` content node is a real
//! template start and escape parity needs no handling here. Every consumer of Kotlin strings (references, statement
//! reads, taint, argument pieces, folding) reads these spans through this one function.

use super::tree::{Node, Point};

/// A `$identifier` template of an ordinary Kotlin string: the name, its exact span and the `$` node before it.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateRef {
    pub name: String,
    /// UTF-16 start and end of the identifier (after the `$`).
    pub start: usize,
    pub end: usize,
    pub start_pos: Point,
    pub end_pos: Point,
    /// Start of the `$` node.
    pub dollar: usize,
}

fn starts_name(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn in_name(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// The length in characters of the identifier at the start of text: plain, or backquoted on one line.
fn name_len(text: &str) -> usize {
    let mut chars = text.chars();
    match chars.next() {
        Some('`') => {
            let body: usize = text
                .chars()
                .skip(1)
                .take_while(|c| !matches!(c, '`' | '\r' | '\n'))
                .count();
            if text.chars().nth(body + 1) == Some('`') && body > 0 {
                body + 2
            } else {
                0
            }
        }
        Some(c) if starts_name(c) => 1 + chars.take_while(|c| in_name(*c)).count(),
        _ => 0,
    }
}

/// The `$identifier` templates of a Kotlin string_literal, in source order; none for other nodes.
pub fn kotlin_template_refs<'t>(n: Node<'t>) -> Vec<TemplateRef> {
    if n.kind() != "string_literal" {
        return vec![];
    }
    let kids = n.children();
    let mut out = Vec::new();
    for (i, d) in kids.iter().enumerate() {
        if d.kind() != "string_content" || d.end() != d.start() + 1 || d.text() != "$" {
            continue;
        }
        let Some(next) = kids
            .get(i + 1)
            .filter(|x| x.kind() == "string_content" && x.start() == d.end())
        else {
            continue;
        };
        let text = next.text();
        let len = name_len(&text);
        if len == 0 {
            continue;
        }
        let name: String = text.chars().take(len).collect();
        let units: usize = name.encode_utf16().count();
        let sp = next.start_pos();
        out.push(TemplateRef {
            name,
            start: next.start(),
            end: next.start() + units,
            start_pos: sp,
            end_pos: Point {
                row: sp.row,
                column: sp.column + units,
            },
            dollar: d.start(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::tree::parse;

    fn refs(src: &str) -> Vec<(String, usize, usize)> {
        let tree = parse("kotlin", src).unwrap();
        let mut out = Vec::new();
        let mut stack = vec![tree.root()];
        while let Some(n) = stack.pop() {
            for r in kotlin_template_refs(n) {
                assert_eq!(n.source_slice(r.start, r.end), r.name);
                out.push((r.name, r.start, r.end));
            }
            stack.extend(n.named_children());
        }
        out.sort_by_key(|r| r.1);
        out
    }

    #[test]
    fn a_dollar_identifier_is_a_template_and_an_escaped_dollar_is_text() {
        assert_eq!(refs("val a = \"x $y z\""), vec![("y".into(), 12, 13)]);
        assert!(refs("val a = \"\\$y\"").is_empty());
        // an escaped backslash leaves the dollar live
        assert_eq!(refs("val a = \"\\\\$y\"").len(), 1);
        assert!(refs("val a = \"$1 $ $\"").is_empty());
    }

    #[test]
    fn identifier_boundaries_follow_kotlin() {
        let r = refs("val a = \"$y.z $_a$b $é1-\"");
        let names: Vec<&str> = r.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(names, vec!["y", "_a", "b", "é1"]);
        assert_eq!(refs("val a = \"$$y\"").len(), 1);
        assert_eq!(refs("val a = \"$`my val`!\"")[0].0, "`my val`");
    }

    #[test]
    fn raw_strings_and_braced_expressions_stay_native() {
        assert!(refs("val a = \"\"\"m $y \\$y\"\"\"").is_empty());
        assert!(refs("val a = \"t ${y}\"").is_empty());
        // a braced expression is a child node, not a recovered reference
        assert_eq!(refs("val a = \"${q} $y\"").len(), 1);
    }

    #[test]
    fn spans_are_utf16_offsets_after_wide_characters() {
        let src = "val a = \"😀é$y\"";
        let r = refs(src);
        assert_eq!(r.len(), 1);
        let units: Vec<u16> = src.encode_utf16().collect();
        assert_eq!(String::from_utf16_lossy(&units[r[0].1..r[0].2]), "y");
        let tree = parse("kotlin", src).unwrap();
        let lit = tree.root().named_children()[0].named_children()[1];
        assert_eq!(kotlin_template_refs(lit)[0].start_pos.column, r[0].1);
    }
}
