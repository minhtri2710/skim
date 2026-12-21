//! Saphyr owns YAML syntax. Keep only the ordered values and source lines used by skim.
mod schema;
#[cfg(test)]
mod tests;

use crate::js::{self, Object, Value};
use saphyr_parser::{Event, Marker, Parser, ScalarStyle, Span, StrInput};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const MAX_DEPTH: usize = 64;
const MAX_ALIASES: usize = 100;
// One unit per expanded node and per 32 bytes of scalar text.
const MAX_ALIAS_WEIGHT: usize = 1_000_000;

#[derive(Clone, Debug)]
pub struct Node {
    pub line: usize,
    pub end_line: usize,
    /// Line containing the exclusive end (OpenAPI provenance).
    pub after: usize,
    pub block_scalar: bool,
    pub kind: Rc<Kind>,
    height: usize,
}

#[derive(Debug)]
pub enum Kind {
    Scalar(Value),
    Map(Vec<(Node, Node)>),
    Seq(Vec<Node>),
}

impl Node {
    pub fn scalar(&self) -> Option<&Value> {
        match &*self.kind {
            Kind::Scalar(v) => Some(v),
            _ => None,
        }
    }

    pub fn entries(&self) -> &[(Node, Node)] {
        match &*self.kind {
            Kind::Map(p) => p,
            _ => &[],
        }
    }

    pub fn get(&self, key: &str) -> Option<&Node> {
        self.entries()
            .iter()
            .find(|(k, _)| k.scalar().and_then(Value::as_str) == Some(key))
            .map(|(_, v)| v)
    }

    fn key(&self) -> String {
        match &*self.kind {
            Kind::Scalar(Value::Null) => String::new(),
            Kind::Scalar(Value::Set(keys)) => format!(
                "{{ {} }}",
                keys.iter()
                    .map(js::to_display)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Kind::Scalar(v) => js::to_display(v),
            Kind::Seq(items) => format!(
                "[ {} ]",
                items
                    .iter()
                    .map(|n| if matches!(n.scalar(), Some(Value::Null)) {
                        "~".into()
                    } else {
                        n.key()
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Kind::Map(items) => format!(
                "{{ {} }}",
                items
                    .iter()
                    .map(|(k, v)| format!("{}: {}", k.key(), v.key()).trim_end().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    pub fn value(&self) -> Value {
        match &*self.kind {
            Kind::Scalar(v) => v.clone(),
            Kind::Seq(items) => Value::Array(items.iter().map(Node::value).collect()),
            Kind::Map(items) => Value::Object(
                items
                    .iter()
                    .map(|(k, v)| (k.key(), v.value()))
                    .collect::<Object>(),
            ),
        }
    }
}

pub fn parse(source: &str) -> Result<Value, String> {
    Ok(document(source)?.value())
}

pub fn document(source: &str) -> Result<Node, String> {
    let mut docs = stream(source, true);
    let Some(first) = docs.next() else {
        return Ok(Node {
            line: 1,
            end_line: 1,
            after: 1,
            block_scalar: false,
            kind: Rc::new(Kind::Scalar(Value::Null)),
            height: 1,
        });
    };
    let first = first.map_err(|e| e.to_string())?;
    if let Some(second) = docs.next() {
        return Err(format!(
            "multiple YAML documents at line {}",
            second.map_err(|e| e.to_string())?.line
        ));
    }
    Ok(first)
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Alias(String),
}

pub fn documents(source: &str) -> Result<Vec<Node>, Error> {
    stream(source, true).collect()
}

/// IaC scans retain repeated service declarations and completed documents on a later syntax error.
pub fn manifests(source: &str) -> impl Iterator<Item = Node> {
    stream(source, false).flatten()
}

fn stream(source: &str, unique: bool) -> impl Iterator<Item = Result<Node, Error>> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut reader = Reader {
        parser: Parser::new_from_str(source),
        lines: source.split('\n').collect(),
        unique,
        legacy: false,
        previous: 0,
        anchors: HashMap::new(),
        aliases: 0,
        weight: 0,
    };
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        match reader.next_document() {
            Ok(Some(doc)) => Some(Ok(doc)),
            Ok(None) => None,
            Err(e) => {
                done = true;
                Some(Err(e))
            }
        }
    })
}

// Account for nested aliases before traversing the shared tree. Bound the cost of
// materializing values, including repeated large scalars, not just alias tokens.
struct Anchor {
    node: Node,
    weight: usize,
    aliases: usize,
}

struct Reader<'a> {
    parser: Parser<'a, StrInput<'a>>,
    lines: Vec<&'a str>,
    unique: bool,
    legacy: bool,
    previous: usize,
    anchors: HashMap<usize, Anchor>,
    aliases: usize,
    weight: usize,
}

impl<'a> Reader<'a> {
    fn diagnostic(&self, mark: Marker, msg: &str) -> String {
        let line = self.lines.get(mark.line() - 1).copied().unwrap_or_default();
        let col = 1 + line
            .chars()
            .take(mark.col())
            .map(char::len_utf16)
            .sum::<usize>();
        format!("{msg} at line {}, column {col}", mark.line())
    }

    fn error(&self, mark: Marker, msg: &str) -> Error {
        Error::Invalid(self.diagnostic(mark, msg))
    }

    fn next(&mut self) -> Result<(Event<'a>, Span), Error> {
        self.parser
            .next()
            .ok_or_else(|| Error::Invalid("unexpected end of YAML".into()))?
            .map_err(|e| self.error(*e.marker(), e.info()))
    }

    fn next_document(&mut self) -> Result<Option<Node>, Error> {
        let (mut event, mut span) = self.next()?;
        if event == Event::StreamStart {
            (event, span) = self.next()?;
        }
        if event == Event::StreamEnd {
            return Ok(None);
        }
        let Event::DocumentStart(explicit) = event else {
            return Err(self.error(span.start, "expected document"));
        };
        let start = span.start.line();
        // Version directives are consumed by Saphyr, not emitted in the event stream.
        let preamble = self.lines.get(self.previous..start - 1).unwrap_or_default();
        self.legacy = false;
        for (offset, line) in preamble.iter().enumerate() {
            let mut words = line.split_whitespace();
            let number = self.previous + offset + 1;
            match words.next() {
                Some("%YAML") if explicit => self.legacy = words.next() == Some("1.1"),
                Some("%TAG") if explicit && words.nth(1).is_none() => {
                    return Err(Error::Invalid(format!(
                        "missing tag prefix at line {number}"
                    )));
                }
                Some("...") if !explicit => {
                    return Err(Error::Invalid(format!(
                        "unexpected document end at line {number}"
                    )));
                }
                _ => {}
            }
        }
        self.anchors.clear();
        self.aliases = 0;
        self.weight = 0;
        let first = self.next()?;
        let mut root = self.node(first, 0, false)?;
        self.previous = root.end_line;
        root.line = start;
        self.next()?; // DocumentEnd
        Ok(Some(root))
    }

    fn node(
        &mut self,
        (event, span): (Event<'a>, Span),
        depth: usize,
        key: bool,
    ) -> Result<Node, Error> {
        let line = span.start.line();
        if depth >= MAX_DEPTH {
            return Err(self.error(span.start, "YAML nesting limit exceeded"));
        }
        let (base, aliases) = (self.weight, self.aliases);
        self.weight += 1;
        let mut after = span.end.line();
        let mut end_line = after;
        let mut block_scalar = false;
        let mut height = 1;
        let (anchor, kind) = match event {
            Event::Alias(id) => {
                let Some(Anchor {
                    node: target,
                    weight: size,
                    aliases: nested,
                }) = self.anchors.get(&id)
                else {
                    return Err(Error::Alias(
                        self.diagnostic(span.start, "cyclic or out-of-document YAML alias"),
                    ));
                };
                if depth + target.height > MAX_DEPTH {
                    return Err(self.error(span.start, "YAML nesting limit exceeded"));
                }
                self.aliases += 1 + nested;
                self.weight += size;
                if self.aliases > MAX_ALIASES || self.weight > MAX_ALIAS_WEIGHT {
                    return Err(Error::Alias(format!(
                        "YAML alias expansion limit exceeded at line {line}"
                    )));
                }
                return Ok(Node {
                    line,
                    end_line,
                    after,
                    block_scalar: false,
                    kind: target.kind.clone(),
                    height: target.height,
                });
            }
            Event::Scalar(s, style, id, tag) => {
                if style == ScalarStyle::Plain {
                    if s.starts_with(['>', '|'])
                        || (key
                            && s == "?"
                            && self
                                .lines
                                .get(line - 1)
                                .and_then(|l| l.chars().nth(span.end.col()))
                                != Some(':'))
                    {
                        return Err(self.error(span.start, "unexpected indicator in plain scalar"));
                    }
                    if key
                        && span.end.line() > line
                        && span.end.col() > 0
                        && self
                            .lines
                            .get(span.end.line() - 1)
                            .is_some_and(|l| !l.starts_with([' ', '\t']))
                    {
                        return Err(
                            self.error(span.start, "unindented continuation of mapping key")
                        );
                    }
                }
                block_scalar = matches!(style, ScalarStyle::Literal | ScalarStyle::Folded);
                if block_scalar && after > line {
                    end_line = after.min(self.lines.len());
                    if span.end.col() == 0
                        || self.lines.get(after - 1).is_some_and(|l| {
                            l.chars().take(span.end.col()).all(char::is_whitespace)
                        })
                    {
                        end_line = end_line.min(after - 1);
                    }
                    while end_line > line && self.lines[end_line - 1].trim().is_empty() {
                        end_line -= 1;
                    }
                }
                self.weight += s.len() / 32;
                let v = schema::scalar(&s, style, tag.as_deref(), self.legacy, key)
                    .map_err(|e| self.error(span.start, e))?;
                (id, Kind::Scalar(v))
            }
            Event::MappingStart(id, ref tag) | Event::SequenceStart(id, ref tag) => {
                let map = matches!(event, Event::MappingStart(..));
                let mut pairs = Vec::new();
                let mut items = Vec::new();
                let mut seen = HashSet::new();
                loop {
                    let (ev, mark) = self.next()?;
                    if matches!(ev, Event::MappingEnd | Event::SequenceEnd) {
                        if !mark.is_empty() {
                            end_line = mark.start.line();
                            after = mark.end.line();
                        } else {
                            after = end_line + usize::from(end_line < self.lines.len());
                        }
                        break;
                    }
                    let child = self.node((ev, mark), depth + 1, map)?;
                    if map {
                        if self.unique
                            && !matches!(child.scalar(), Some(Value::Symbol(_)))
                            && !seen.insert(child.key())
                        {
                            return Err(self.error(mark.start, "duplicate mapping key"));
                        }
                        let next = self.next()?;
                        let value = self.node(next, depth + 1, false)?;
                        height = height.max(1 + child.height.max(value.height));
                        end_line = value.end_line.max(child.end_line);
                        pairs.push((child, value));
                    } else {
                        height = height.max(1 + child.height);
                        end_line = child.end_line;
                        items.push(child);
                    }
                }
                schema::collection(map, pairs, items, tag.as_deref())
                    .map(|kind| (id, kind))
                    .map_err(|e| self.error(span.start, e))?
            }
            _ => return Err(self.error(span.start, "expected YAML value")),
        };
        let node = Node {
            line,
            end_line,
            after,
            block_scalar,
            kind: Rc::new(kind),
            height,
        };
        if anchor != 0 {
            self.anchors.insert(
                anchor,
                Anchor {
                    node: node.clone(),
                    weight: self.weight - base,
                    aliases: self.aliases - aliases,
                },
            );
        }
        Ok(node)
    }
}
