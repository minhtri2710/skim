//! A minimal TOML editor for one table: adds, replaces or removes [<name>] (with its subtables [<name>.*]) and
//! leaves every other byte untouched. It refuses files that define the table in a form it cannot edit safely:
//! arrays of tables, inline tables, or dotted keys reaching into it (src/install/toml.ts).

use super::EditError;

struct Line {
    start: usize,
    end: usize,
    text: String,
    /// Normalized header name of a [table] line, "[[...]]" headers prefixed with "[[".
    header: Option<String>,
    /// The line starts inside a multi-line string.
    quoted: bool,
}

fn normalize_key(raw: &str) -> String {
    raw.split('.')
        .map(|s| {
            let s = skim_core::js::trim(s);
            for q in ['"', '\''] {
                if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
                    return s[1..s.len() - 1].to_string();
                }
            }
            s.to_string()
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Lines outside multi-line strings, with table headers recognized.
fn scan(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut pos = 0;
    let mut in_string: Option<&'static str> = None;
    while pos < text.len() {
        let end = text[pos..].find('\n').map_or(text.len(), |i| pos + i + 1);
        let line = &text[pos..end];
        let mut entry = Line {
            start: pos,
            end,
            text: line.to_string(),
            header: None,
            quoted: in_string.is_some(),
        };
        if in_string.is_none() {
            let body = skim_core::re!(r"\r?\n$").replace_first(line, "");
            if let Some(h) =
                skim_core::re!(r"^\s*(\[\[?)\s*([^\]]+?)\s*\]\]?\s*(#.*)?$").exec(&body)
            {
                entry.header = Some(format!(
                    "{}{}",
                    if h.get(1).as_deref() == Some("[[") {
                        "[["
                    } else {
                        ""
                    },
                    normalize_key(&h.get(2).unwrap_or_default())
                ));
            }
        }
        advance_string_state(line, &mut in_string);
        lines.push(entry);
        pos = end;
    }
    lines
}

/// Updates multi-line string state across one line, respecting `#` comments, single-line strings,
/// and backslash escapes in basic strings.
fn advance_string_state(line: &str, in_string: &mut Option<&'static str>) {
    let bytes = line.as_bytes();
    let mut single: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(delim) = *in_string {
            if delim == "\"\"\"" {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i..].starts_with(b"\"\"\"") {
                    let run = bytes[i..].iter().take_while(|&&b| b == b'"').count();
                    i += run.min(5);
                    *in_string = None;
                    continue;
                }
            } else if bytes[i..].starts_with(b"'''") {
                let run = bytes[i..].iter().take_while(|&&b| b == b'\'').count();
                i += run.min(5);
                *in_string = None;
                continue;
            }
            i += 1;
        } else if let Some(q) = single {
            if q == b'"' && bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                single = None;
            }
            i += 1;
        } else if bytes[i] == b'#' {
            break;
        } else if bytes[i..].starts_with(b"\"\"\"") {
            *in_string = Some("\"\"\"");
            i += 3;
        } else if bytes[i..].starts_with(b"'''") {
            *in_string = Some("'''");
            i += 3;
        } else if bytes[i] == b'"' || bytes[i] == b'\'' {
            single = Some(bytes[i]);
            i += 1;
        } else {
            i += 1;
        }
    }
}

fn belongs(header: &str, name: &str) -> bool {
    header == name || header.starts_with(&format!("{name}."))
}

/// Fails when [name] is defined in a form other than plain [name] / [name.*] tables.
fn assert_editable(lines: &[Line], name: &str) -> Result<(), EditError> {
    // true when a table or key named n is name itself, inside it, or one of its ancestors
    let overlaps = |n: &str| belongs(n, name) || belongs(name, n);
    let mut table = String::new();
    for l in lines {
        if l.quoted {
            continue;
        }
        if let Some(h) = &l.header {
            if let Some(inner) = h.strip_prefix("[[")
                && overlaps(inner)
            {
                return Err(EditError(format!(
                    "array of tables [[{inner}]] cannot be edited safely"
                )));
            }
            table = h.clone();
            continue;
        }
        // keys inside [name] itself are replaced with the table; elsewhere a key reaching name is an inline table or dotted key
        if belongs(&table, name) {
            continue;
        }
        let Some(key) = skim_core::re!(r#"^\s*([A-Za-z0-9_\-."' ]+?)\s*="#).exec(&l.text) else {
            continue;
        };
        let k = key.get(1).unwrap_or_default();
        let full = normalize_key(&if table.is_empty() {
            k
        } else {
            format!("{table}.{k}")
        });
        if overlaps(&full) {
            return Err(EditError(format!(
                "{full} is defined as an inline table or dotted key, which cannot be edited safely"
            )));
        }
    }
    Ok(())
}

/// The line ranges [name] and its subtables take; tables that follow each other are one range.
fn blocks(lines: &[Line], name: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        let Some(header) = &l.header else { continue };
        if belongs(header, name) {
            open.get_or_insert(i);
        } else if let Some(o) = open.take() {
            out.push((o, i));
        }
    }
    out.extend(open.map(|o| (o, lines.len())));
    out
}

/// The text with [name] set to body (the table body after its header line); other bytes kept.
pub fn set_table(text: &str, name: &str, body: &str) -> Result<String, EditError> {
    let lines = scan(text);
    assert_editable(&lines, name)?;
    let table = format!("[{name}]\n{body}");
    let found = blocks(&lines, name);
    if found.is_empty() {
        if text.is_empty() {
            return Ok(table);
        }
        return Ok(format!(
            "{text}{}\n{table}",
            if text.ends_with('\n') { "" } else { "\n" }
        ));
    }
    let mut out = String::new();
    let mut pos = 0;
    for (i, (b0, b1)) in found.iter().enumerate() {
        let start = lines[*b0].start;
        let end = lines[b1 - 1].end;
        // keep the blank lines that separate the block from the next table
        let trailing = skim_core::re!(r"\n((?:[ \t]*\r?\n)*)$")
            .exec(&text[start..end])
            .and_then(|m| m.get(1))
            .unwrap_or_default();
        out.push_str(&text[pos..start]);
        if i == 0 {
            out.push_str(&table);
            out.push_str(&trailing);
        }
        pos = end;
    }
    out.push_str(&text[pos..]);
    Ok(out)
}

/// The text without [name] and its subtables; unchanged when absent.
pub fn remove_table(text: &str, name: &str) -> Result<String, EditError> {
    let lines = scan(text);
    assert_editable(&lines, name)?;
    let mut out = String::new();
    let mut pos = 0;
    for (b0, b1) in blocks(&lines, name) {
        let mut start = lines[b0].start;
        let end = lines[b1 - 1].end;
        // a table at the end of the file also takes the blank line that set_table put before it
        if end == text.len() && text[..start].ends_with("\n\n") {
            start -= 1;
        }
        out.push_str(&text[pos..start]);
        pos = end;
    }
    out.push_str(&text[pos..]);
    Ok(out)
}

/// True when the text has a [name] table.
pub fn has_table(text: &str, name: &str) -> bool {
    scan(text)
        .iter()
        .any(|l| l.header.as_deref().is_some_and(|h| belongs(h, name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triple_quotes_in_comments_and_single_strings_do_not_desync_scanner() {
        let doc = concat!(
            "# note: \"\"\" not a multiline string\n",
            "a = '\"\"\"'\n",
            "b = \"'''\"\n",
            "c = \"escaped \\\" quote\" # '''\n",
            "[mcp_servers.skim]\n",
            "command = \"skim\"\n",
        );
        assert!(has_table(doc, "mcp_servers.skim"));
        let updated = set_table(doc, "mcp_servers.skim", "command = \"new\"\n").unwrap();
        assert!(updated.contains("command = \"new\""));
        assert!(!updated.contains("command = \"skim\""));
        let removed = remove_table(doc, "mcp_servers.skim").unwrap();
        assert!(!has_table(&removed, "mcp_servers.skim"));
    }

    #[test]
    fn a_table_and_its_subtable_with_a_blank_line_between_are_one_block() {
        let doc = concat!(
            "x = 1\n",
            "\n",
            "[mcp_servers.skim]\n",
            "command = \"old\"\n",
            "\n",
            "[mcp_servers.skim.env]\n",
            "A = \"1\"\n",
        );
        let name = "mcp_servers.skim";
        assert_eq!(remove_table(doc, name).unwrap(), "x = 1\n");
        assert_eq!(
            set_table(doc, name, "command = \"new\"\n").unwrap(),
            "x = 1\n\n[mcp_servers.skim]\ncommand = \"new\"\n"
        );
        assert_eq!(
            remove_table(&format!("{doc}\n[other]\n"), name).unwrap(),
            "x = 1\n\n[other]\n"
        );
    }

    #[test]
    fn real_multiline_strings_still_hide_fake_table_headers() {
        let doc = concat!(
            "desc = \"\"\"\n",
            "[mcp_servers.skim]\n",
            "\"\"\"\n",
            "lit = '''\n",
            "[mcp_servers.skim]\n",
            "'''\n",
            "[other]\n",
            "x = 1\n",
        );
        assert!(!has_table(doc, "mcp_servers.skim"));
        assert!(has_table(doc, "other"));
        let updated = set_table(doc, "mcp_servers.skim", "command = \"skim\"\n").unwrap();
        assert!(has_table(&updated, "mcp_servers.skim"));
        assert_eq!(updated.matches("[mcp_servers.skim]").count(), 3);
    }
}
