//! Markdown rendering of a packet for PR comments and job summaries (src/output/markdown.ts).

use super::packet::{Packet, Surface, confidence_of, render_step};

/// Escapes text so GitHub renders it literally (no emphasis, links, HTML or tables).
fn escape_markdown(text: &str) -> String {
    crate::re!(r"[\\`*_\[\]<>#|~]")
        .replace_with(text, |m| format!("\\{}", m.get(0).unwrap_or_default()))
}

fn numbered(line: &str) -> bool {
    crate::re!(r"^\s*\d+\| ").test(line)
}

/// A section line as a list item; indented lines and lines that are list items themselves nest one level.
/// Line breaks inside a line become spaces, so it stays one item.
fn list_item(line: &str) -> String {
    let line = &crate::re!(r"[\n\r\u2028\u2029]+").replace_with(line, |_| " ".into());
    let m = crate::re!(r"^(\s*)(?:- )?(.*)$")
        .exec(line)
        .expect("matches any line");
    let indent = m.get(1).unwrap_or_default();
    let nested = !indent.is_empty() || crate::re!(r"^\s*- ").test(line);
    format!(
        "{}- {}",
        if nested { "  " } else { "" },
        escape_markdown(crate::js::trim(&m.get(2).unwrap_or_default()))
    )
}

/// The title as a heading, confidence and caveats as a quote, sections as lists (numbered source lines as code
/// blocks), and Next as commands.
pub fn render_markdown(packet: &Packet) -> String {
    let mut out: Vec<String> = vec![
        format!("### {}", escape_markdown(&packet.title)),
        String::new(),
    ];
    let mut notes: Vec<String> = Vec::new();
    if let Some(c) = confidence_of(&packet.evidence) {
        notes.push(format!(
            "confidence: {} ({}; min {})",
            c.label,
            c.sources.join(", "),
            crate::js::to_fixed(c.min, 2)
        ));
    }
    notes.extend(packet.caveats.iter().map(|x| format!("caveat: {x}")));
    if !notes.is_empty() {
        out.extend(notes.iter().map(|n| format!("> {}  ", escape_markdown(n))));
        out.push(String::new());
    }
    for s in &packet.sections {
        out.push(format!("#### {}", escape_markdown(&s.title)));
        out.push(String::new());
        if !s.lines.is_empty() && s.lines.iter().all(|l| numbered(l)) {
            let longest = s
                .lines
                .iter()
                .flat_map(|l| backtick_runs(l))
                .max()
                .unwrap_or(0);
            let fence = "`".repeat(3.max(longest + 1));
            out.push(fence.clone());
            out.extend(s.lines.iter().cloned());
            out.push(fence);
        } else {
            out.extend(s.lines.iter().map(|l| list_item(l)));
        }
        out.push(String::new());
    }
    let mut next: Vec<String> = Vec::new();
    for n in &packet.next {
        if let Some(step) = render_step(n, Surface::Cli)
            && !next.contains(&step)
        {
            next.push(step);
        }
    }
    if !next.is_empty() {
        out.push("Next:".into());
        out.push(String::new());
        out.extend(next.iter().map(|n| format!("- `{n}`")));
        out.push(String::new());
    }
    out.join("\n")
}

/// Lengths of the backtick runs of a line.
fn backtick_runs(line: &str) -> Vec<usize> {
    let mut runs = Vec::new();
    let mut n = 0;
    for c in line.chars() {
        if c == '`' {
            n += 1;
        } else if n > 0 {
            runs.push(n);
            n = 0;
        }
    }
    if n > 0 {
        runs.push(n);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_with_line_breaks_is_one_list_item() {
        assert_eq!(list_item("a\n- b\r\nc\u{2028}d"), "- a - b c d");
        assert_eq!(list_item("  - a\rb"), "  - a b");
        assert_eq!(list_item("plain"), "- plain");
    }
}
