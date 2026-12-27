//! Surgical edits of JSON and comment-free JSONC files: set or remove one member at a key path and leave every
//! other byte of the file as it was (src/install/jsonedit.ts). Files with comments are refused by the caller.

use super::EditError;
use skim_core::js::{self, Value};

#[derive(Clone)]
struct Member {
    key: String,
    key_start: usize,
    value: Node,
}

#[derive(Clone)]
enum Node {
    Object {
        start: usize,
        end: usize,
        members: Vec<Member>,
    },
    Other {
        start: usize,
        end: usize,
    },
}

impl Node {
    fn start(&self) -> usize {
        match self {
            Node::Object { start, .. } | Node::Other { start, .. } => *start,
        }
    }

    fn end(&self) -> usize {
        match self {
            Node::Object { end, .. } | Node::Other { end, .. } => *end,
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
    comments: bool,
}

impl<'a> Parser<'a> {
    fn fail<T>(&self, what: &str) -> Result<T, EditError> {
        Err(EditError(format!(
            "invalid JSON at offset {}: {what}",
            js::utf16_len(&self.text[..self.pos])
        )))
    }

    fn at(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn skip(&mut self) -> Result<(), EditError> {
        loop {
            while let Some(c) = self.at() {
                if !js::is_js_whitespace(c) {
                    break;
                }
                self.pos += c.len_utf8();
            }
            let rest = &self.text[self.pos..];
            if rest.starts_with("//") {
                self.comments = true;
                self.pos = rest.find('\n').map_or(self.text.len(), |i| self.pos + i);
            } else if let Some(inner) = rest.strip_prefix("/*") {
                self.comments = true;
                match inner.find("*/") {
                    None => return self.fail("unterminated comment"),
                    Some(i) => self.pos += 2 + i + 2,
                }
            } else {
                return Ok(());
            }
        }
    }

    fn string(&mut self) -> Result<String, EditError> {
        let start = self.pos;
        self.pos += 1;
        let bytes = self.text.as_bytes();
        while self.pos < bytes.len() && bytes[self.pos] != b'"' {
            self.pos += if bytes[self.pos] == b'\\' { 2 } else { 1 };
        }
        if self.pos >= bytes.len() {
            // an escape cut off by the end of the text counts past it
            self.pos = bytes.len();
            return self.fail("unterminated string");
        }
        self.pos += 1;
        match js::parse_json(&self.text[start..self.pos]) {
            Ok(Value::String(s)) => Ok(s),
            _ => self.fail("invalid string"),
        }
    }

    fn value(&mut self) -> Result<Node, EditError> {
        self.skip()?;
        let start = self.pos;
        match self.at() {
            Some('{') => {
                self.pos += 1;
                let mut members = Vec::new();
                loop {
                    self.skip()?;
                    if self.at() == Some('}') {
                        break;
                    }
                    if self.at() != Some('"') {
                        return self.fail("expected a key");
                    }
                    let key_start = self.pos;
                    let key = self.string()?;
                    self.skip()?;
                    if self.at() != Some(':') {
                        return self.fail("expected ':'");
                    }
                    self.pos += 1;
                    let value = self.value()?;
                    members.push(Member {
                        key,
                        key_start,
                        value,
                    });
                    self.skip()?;
                    match self.at() {
                        Some(',') => self.pos += 1,
                        Some('}') => {}
                        _ => return self.fail("expected ',' or '}'"),
                    }
                }
                self.pos += 1;
                Ok(Node::Object {
                    start,
                    end: self.pos,
                    members,
                })
            }
            Some('[') => {
                self.pos += 1;
                loop {
                    self.skip()?;
                    if self.at() == Some(']') {
                        break;
                    }
                    self.value()?;
                    self.skip()?;
                    match self.at() {
                        Some(',') => self.pos += 1,
                        Some(']') => {}
                        _ => return self.fail("expected ',' or ']'"),
                    }
                }
                self.pos += 1;
                Ok(Node::Other {
                    start,
                    end: self.pos,
                })
            }
            Some('"') => {
                self.string()?;
                Ok(Node::Other {
                    start,
                    end: self.pos,
                })
            }
            _ => {
                let rest = &self.text[self.pos..];
                let n = literal_len(rest);
                if n == 0 {
                    return self.fail("unexpected character");
                }
                self.pos += n;
                Ok(Node::Other {
                    start,
                    end: self.pos,
                })
            }
        }
    }
}

/// Length of a leading true, false, null or number (-?\d+(\.\d+)?([eE][+-]?\d+)?), else 0.
fn literal_len(s: &str) -> usize {
    for lit in ["true", "false", "null"] {
        if s.starts_with(lit) {
            return lit.len();
        }
    }
    let b = s.as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let d = digits(i);
    if d == 0 {
        return 0;
    }
    i += d;
    if b.get(i) == Some(&b'.') && digits(i + 1) > 0 {
        i += 1 + digits(i + 1);
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if digits(j) > 0 {
            i = j + digits(j);
        }
    }
    i
}

fn parse(text: &str) -> Result<(Node, bool), EditError> {
    let mut p = Parser {
        text,
        pos: 0,
        comments: false,
    };
    let root = p.value()?;
    p.skip()?;
    if p.pos != text.len() {
        return p.fail("trailing content");
    }
    Ok((root, p.comments))
}

/// True when the JSON(C) text has // or /* comments. Fails on invalid JSON(C).
pub fn has_comments(text: &str) -> Result<bool, EditError> {
    Ok(parse(text)?.1)
}

/// The value at path in a JSON(C) text, or None.
pub fn get_path(text: &str, path: &[&str]) -> Result<Option<Value>, EditError> {
    let mut v = parse(text)?.0;
    for key in path {
        let Node::Object { members, .. } = &v else {
            return Ok(None);
        };
        let Some(m) = members.iter().find(|m| m.key == *key) else {
            return Ok(None);
        };
        v = m.value.clone();
    }
    Ok(js::parse_json(&text[v.start()..v.end()]).ok())
}

fn line_indent(text: &str, pos: usize) -> String {
    let line_start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    text[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// The smallest indentation of an indented line, else two spaces.
fn indent_unit(text: &str) -> String {
    let mut unit: Option<String> = None;
    for line in text.split('\n').skip(1) {
        let ws: String = line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let next = line[ws.len()..].chars().next();
        if ws.is_empty() || next.is_none_or(js::is_js_whitespace) {
            continue;
        }
        if unit.as_ref().is_none_or(|u| ws.len() < u.len()) {
            unit = Some(ws);
        }
    }
    unit.unwrap_or_else(|| "  ".into())
}

/// JSON.stringify(value, null, unit), its continuation lines prefixed with indent.
fn serialize(value: &Value, unit: &str, indent: &str) -> String {
    let two = value.to_json_pretty();
    two.split('\n')
        .map(|l| {
            let n = l.len() - l.trim_start_matches(' ').len();
            format!("{}{}", unit.repeat(n / 2), &l[n..])
        })
        .collect::<Vec<_>>()
        .join(&format!("\n{indent}"))
}

fn root_object(text: &str) -> Result<(usize, usize, Vec<Member>), EditError> {
    match parse(text)?.0 {
        Node::Object {
            start,
            end,
            members,
        } => Ok((start, end, members)),
        Node::Other { .. } => Err(EditError("the top level is not an object".into())),
    }
}

fn wrap(path: &[&str], value: &Value) -> Value {
    let mut nested = value.clone();
    for k in path.iter().rev() {
        let mut o = js::Object::new();
        o.insert((*k).to_string(), nested);
        nested = Value::Object(o);
    }
    nested
}

/// Sets the member at path to value (creating missing parent objects); other bytes are kept.
pub fn set_path(text: &str, path: &[&str], value: &Value) -> Result<String, EditError> {
    let unit = indent_unit(text);
    let (mut start, mut end, mut members) = root_object(text)?;
    for (i, key) in path.iter().enumerate() {
        let member = members.iter().find(|m| m.key == *key).cloned();
        if let Some(m) = &member
            && i == path.len() - 1
        {
            let indent = line_indent(text, m.key_start);
            return Ok(format!(
                "{}{}{}",
                &text[..m.value.start()],
                serialize(value, &unit, &indent),
                &text[m.value.end()..]
            ));
        }
        let Some(m) = member else {
            let nested = wrap(&path[i + 1..], value);
            if let Some(last) = members.last() {
                let indent = line_indent(text, last.key_start);
                return Ok(format!(
                    "{},\n{indent}{}: {}{}",
                    &text[..last.value.end()],
                    js::quote(key),
                    serialize(&nested, &unit, &indent),
                    &text[last.value.end()..]
                ));
            }
            let outer = line_indent(text, start);
            let indent = format!("{outer}{unit}");
            return Ok(format!(
                "{}{{\n{indent}{}: {}\n{outer}}}{}",
                &text[..start],
                js::quote(key),
                serialize(&nested, &unit, &indent),
                &text[end..]
            ));
        };
        match m.value {
            Node::Object {
                start: s,
                end: e,
                members: ms,
            } => {
                start = s;
                end = e;
                members = ms;
            }
            Node::Other { .. } => {
                return Err(EditError(format!(
                    "\"{}\" is not an object",
                    path[..=i].join(".")
                )));
            }
        }
    }
    Err(EditError("empty key path".into()))
}

/// Removes the member at path, then every parent on the path that the removal left empty. Returns the text
/// unchanged when the member does not exist.
pub fn remove_path(text: &str, path: &[&str]) -> Result<String, EditError> {
    let mut text = text.to_string();
    for depth in (1..=path.len()).rev() {
        let (rs, re, rm) = root_object(&text)?;
        let mut chain: Vec<(usize, usize, Vec<Member>)> = vec![(rs, re, rm)];
        let mut member: Option<Member> = None;
        for i in 0..depth {
            let Some(m) = chain[i].2.iter().find(|m| m.key == path[i]).cloned() else {
                return Ok(text);
            };
            if i < depth - 1 {
                match &m.value {
                    Node::Object {
                        start,
                        end,
                        members,
                    } => chain.push((*start, *end, members.clone())),
                    Node::Other { .. } => return Ok(text),
                }
            }
            member = Some(m);
        }
        let member = member.expect("depth >= 1");
        if depth < path.len() {
            match &member.value {
                Node::Object { members, .. } if members.is_empty() => {}
                _ => return Ok(text),
            }
        }
        let (pstart, pend, pmembers) = &chain[depth - 1];
        let k = pmembers
            .iter()
            .position(|m| m.key_start == member.key_start)
            .expect("member of its parent");
        text = if pmembers.len() == 1 {
            format!("{}{{}}{}", &text[..*pstart], &text[*pend..])
        } else if k > 0 {
            format!(
                "{}{}",
                &text[..pmembers[k - 1].value.end()],
                &text[member.value.end()..]
            )
        } else {
            format!(
                "{}{}",
                &text[..member.key_start],
                &text[pmembers[1].key_start..]
            )
        };
    }
    Ok(text)
}

/// True when the text is an object without members.
pub fn is_empty_object(text: &str) -> Result<bool, EditError> {
    Ok(root_object(text)?.2.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_ending_in_a_backslash_inside_a_string_is_invalid_json() {
        assert_eq!(
            has_comments("{\"a\": \"b\\"),
            Err(EditError(
                "invalid JSON at offset 9: unterminated string".into()
            ))
        );
    }
}
