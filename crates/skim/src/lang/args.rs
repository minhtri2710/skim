//! Call and decorator arguments as written (src/lang/args.ts).

use indexmap::IndexMap;

use super::tree::Node;
use skim_core::js;
use skim_core::re;

/// One argument of a call or decorator as written.
#[derive(Clone, Debug, PartialEq)]
pub struct Arg {
    /// Keyword or annotation key, None for positional arguments.
    pub name: Option<String>,
    pub text: String,
    /// Static string value when the argument is a string literal or a concatenation of them.
    pub str: Option<String>,
    /// Every string literal inside the argument, in source order.
    pub strings: Vec<String>,
    /// Static parts of a string with a run-time value between each two; None when no literal is part of it.
    pub pieces: Option<Vec<String>>,
    /// Keyed values nested in the argument.
    pub keys: IndexMap<String, String>,
    /// "a.b.c" split into receiver "a.b" and name "c" when the argument is a plain (dotted) name.
    pub reference: Option<(Option<String>, String)>,
}

const STRING_TYPES: &[&str] = &[
    "string",
    "concatenated_string",
    "interpreted_string_literal",
    "raw_string_literal",
    "string_literal",
    "text_block",
];
const REF_TYPES: &[&str] = &[
    "identifier",
    "attribute",
    "selector_expression",
    "field_access",
    "scoped_identifier",
    "field_identifier",
];
const BINARY_TYPES: &[&str] = &["binary_operator", "binary_expression"];

fn first_named<'t>(n: &Node<'t>) -> Option<Node<'t>> {
    n.named_children().into_iter().next()
}

fn static_string(n: Option<Node>) -> Option<String> {
    let n = n?;
    let t = n.kind();
    if t == "parenthesized_expression" || t == "literal_element" {
        return static_string(first_named(&n));
    }
    if t == "concatenated_string" {
        let parts: Vec<Option<String>> = n
            .named_children()
            .into_iter()
            .map(|c| static_string(Some(c)))
            .collect();
        return if parts.iter().all(Option::is_some) {
            Some(parts.into_iter().map(Option::unwrap).collect())
        } else {
            None
        };
    }
    if BINARY_TYPES.contains(&t) && n.field("operator").map(|o| o.text()).as_deref() == Some("+") {
        let l = static_string(n.field("left"));
        let r = static_string(n.field("right"));
        return match (l, r) {
            (Some(l), Some(r)) => Some(l + &r),
            _ => None,
        };
    }
    if !STRING_TYPES.contains(&t) {
        return None;
    }
    let text = n.text();
    Some(
        re!(r#"^[rbfuRBFU]*("""|'''|"|'|`)([\s\S]*)\1$"#)
            .exec(&text)
            .and_then(|m| m.get(2))
            .unwrap_or(text),
    )
}

/// The common escapes of string literals, decoded.
fn unescape(text: &str) -> String {
    re!(r#"\\([ntr"'\\])"#).replace_with(text, |m| match m.get(1).unwrap().as_str() {
        "n" => "\n".into(),
        "t" => "\t".into(),
        "r" => "\r".into(),
        c => c.into(),
    })
}

/// Pieces a then b, the last piece of a joined with the first of b.
fn concat(a: &[String], b: &[String]) -> Vec<String> {
    let mut out: Vec<String> = a[..a.len() - 1].to_vec();
    out.push(format!("{}{}", a[a.len() - 1], b[0]));
    out.extend_from_slice(&b[1..]);
    out
}

fn hole() -> Vec<String> {
    vec![String::new(), String::new()]
}

fn pieces(n: Option<Node>) -> Option<Vec<String>> {
    let n = n?;
    let t = n.kind();
    if t == "parenthesized_expression" || t == "literal_element" {
        return pieces(first_named(&n));
    }
    if t == "concatenated_string" {
        return Some(
            n.named_children()
                .into_iter()
                .fold(vec![String::new()], |acc, c| {
                    concat(&acc, &pieces(Some(c)).unwrap_or_else(hole))
                }),
        );
    }
    if BINARY_TYPES.contains(&t) {
        let op = n.field("operator").map(|o| o.text());
        let left = pieces(n.field("left"));
        if op.as_deref() == Some("%") {
            return match left {
                Some(l) if l.len() == 1 => Some(
                    re!(r"%(\(\w+\))?[sdifr]")
                        .split(&l[0])
                        .into_iter()
                        .enumerate()
                        .filter(|(i, _)| i % 2 == 0)
                        .map(|(_, s)| s.unwrap_or_default())
                        .collect(),
                ),
                _ => None,
            };
        }
        if op.as_deref() != Some("+") {
            return None;
        }
        let right = pieces(n.field("right"));
        if left.is_none() && right.is_none() {
            return None;
        }
        return Some(concat(
            &left.unwrap_or_else(hole),
            &right.unwrap_or_else(hole),
        ));
    }
    if !STRING_TYPES.contains(&t) && t != "encapsed_string" && t != "template_string" {
        return None;
    }
    let interpolation =
        re!("interpolat|substitution|^variable_name$|^simple_expansion$|^expansion$");
    let templates = super::template::kotlin_template_refs(n);
    if templates.is_empty()
        && !n
            .named_children()
            .iter()
            .any(|c| interpolation.test(c.kind()))
    {
        return static_string(Some(n)).map(|s| vec![unescape(&s)]);
    }
    let content = re!(
        r"^(string_content|string_fragment|escape_sequence|\w*literal_content|text_fragment|multiline_string_fragment)$"
    );
    let mut out = vec![String::new()];
    let mut skip_to = 0;
    for c in n.children() {
        if c.start() < skip_to {
            continue;
        }
        if let Some(t) = templates.iter().find(|t| t.dollar == c.start()) {
            out.push(String::new());
            skip_to = t.end;
            // the rest of the text node after the name stays literal
            let rest = c
                .next_sibling()
                .map(|x| x.source_slice(t.end, x.end()))
                .unwrap_or_default();
            out.last_mut().unwrap().push_str(&unescape(&rest));
        } else if interpolation.test(c.kind()) {
            out.push(String::new());
        } else if content.test(c.kind()) {
            let last = out.last_mut().unwrap();
            last.push_str(&unescape(&c.text()));
        }
    }
    Some(out)
}

fn strings(n: Node) -> Vec<String> {
    if let Some(s) = static_string(Some(n)) {
        return vec![s];
    }
    n.named_children().into_iter().flat_map(strings).collect()
}

fn keys(n: Node, out: &mut IndexMap<String, String>) {
    let t = n.kind();
    let (key, value) = if t == "keyed_element" {
        let kids = n.named_children();
        (kids.first().copied(), kids.get(1).copied())
    } else if t == "keyword_argument" || t == "element_value_pair" || t == "pair" {
        (
            n.field(if t == "keyword_argument" {
                "name"
            } else {
                "key"
            }),
            n.field("value"),
        )
    } else {
        (None, None)
    };
    if let (Some(k), Some(v)) = (key, value) {
        out.entry(k.text())
            .or_insert_with(|| static_string(Some(v)).unwrap_or_else(|| v.text()));
    }
    for c in n.named_children() {
        keys(c, out);
    }
}

fn reference(n: &Node) -> Option<(Option<String>, String)> {
    if !REF_TYPES.contains(&n.kind()) {
        return None;
    }
    let text = js::strip_ws(&n.text());
    let units: Vec<u16> = text.encode_utf16().collect();
    match units.iter().rposition(|&u| u == b'.' as u16) {
        None => Some((None, text)),
        Some(d) => Some((
            Some(String::from_utf16_lossy(&units[..d])),
            String::from_utf16_lossy(&units[d + 1..]),
        )),
    }
}

fn arg(name: Option<String>, value: Node) -> Arg {
    let mut k = IndexMap::new();
    keys(value, &mut k);
    Arg {
        name,
        text: js::collapse_ws(&value.text()),
        str: static_string(Some(value)),
        strings: strings(value),
        pieces: pieces(Some(value)),
        keys: k,
        reference: reference(&value),
    }
}

fn is_comment(n: &Node) -> bool {
    n.kind().contains("comment")
}

/// Arguments of an argument list node.
pub fn args_of(list: Option<Node>) -> Vec<Arg> {
    let Some(list) = list else { return Vec::new() };
    let mut out = Vec::new();
    for c in list.named_children() {
        if is_comment(&c) {
            continue;
        }
        let t = c.kind();
        if t == "keyword_argument" || t == "element_value_pair" {
            let k = c.field(if t == "keyword_argument" {
                "name"
            } else {
                "key"
            });
            let v = c.field("value");
            if let (Some(k), Some(v)) = (k, v) {
                out.push(arg(Some(k.text()), v));
            }
        } else if t == "value_argument" || t == "argument" || t == "attribute_argument" {
            let kids: Vec<Node> = c
                .named_children()
                .into_iter()
                .filter(|k| !is_comment(k))
                .collect();
            let v = c.field("value").or_else(|| kids.last().copied());
            let label = c
                .field("name")
                .or_else(|| if kids.len() > 1 { Some(kids[0]) } else { None })
                .or_else(|| {
                    c.named_children()
                        .into_iter()
                        .find(|k| k.kind() == "named_argument")
                });
            if let Some(v) = v {
                out.push(arg(
                    label.map(|l| re!(r"[:=\s]+$").replace_first(&l.text(), "")),
                    v,
                ));
            }
        } else if t == "named_argument" {
            let kids = c.named_children();
            if kids.len() >= 2 {
                out.push(arg(
                    Some(re!(r"[:\s]+$").replace_first(&kids[0].text(), "")),
                    *kids.last().unwrap(),
                ));
            }
        } else {
            out.push(arg(None, c));
        }
    }
    out
}

/// A decorator's name and arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct Decorator {
    pub name: String,
    pub args: Vec<Arg>,
}

/// A Rust outer attribute such as #[get("/path")] as a decorator: its path and, when it opens with a string
/// literal, that string as the first argument.
pub fn rust_attribute(n: Node) -> Option<Decorator> {
    if n.kind() != "attribute_item" {
        return None;
    }
    let m = re!(r#"^#\[\s*([\w:]+)\s*(?:\(\s*"((?:[^"\\]|\\.)*)")?[\s\S]*\]$"#).exec(&n.text())?;
    let args = match m.get(2) {
        Some(s) => vec![Arg {
            name: None,
            text: format!("\"{s}\""),
            str: Some(s.clone()),
            strings: vec![s.clone()],
            pieces: Some(vec![s]),
            keys: IndexMap::new(),
            reference: None,
        }],
        None => Vec::new(),
    };
    Some(Decorator {
        name: m.get(1)?,
        args,
    })
}

/// Name and arguments of a Python decorator, a Java or Kotlin annotation, or a C# attribute.
pub fn decorator_of(n: Node) -> Option<Decorator> {
    let t = n.kind();
    if t == "attribute" {
        let name = n.field("name")?.text();
        if name.is_empty() {
            return None;
        }
        return Some(Decorator {
            name,
            args: args_of(
                n.named_children()
                    .into_iter()
                    .find(|c| c.kind() == "attribute_argument_list"),
            ),
        });
    }
    if t == "annotation" && n.field("name").is_none() {
        let inner = n
            .named_children()
            .into_iter()
            .find(|c| c.kind() == "user_type" || c.kind() == "constructor_invocation");
        let ty = match inner {
            Some(i) if i.kind() == "constructor_invocation" => i
                .named_children()
                .into_iter()
                .find(|c| c.kind() == "user_type"),
            other => other,
        };
        let args = match inner {
            Some(i) if i.kind() == "constructor_invocation" => i
                .named_children()
                .into_iter()
                .find(|c| c.kind() == "value_arguments"),
            _ => None,
        };
        return ty.map(|ty| Decorator {
            name: js::strip_ws(&ty.text()),
            args: args_of(args),
        });
    }
    if t == "decorator" {
        let expr = n.named_children().into_iter().find(|c| !is_comment(c))?;
        if expr.kind() == "call" {
            return Some(Decorator {
                name: js::strip_ws(&expr.field("function").unwrap().text()),
                args: args_of(expr.field("arguments")),
            });
        }
        return Some(Decorator {
            name: js::strip_ws(&expr.text()),
            args: Vec::new(),
        });
    }
    if t == "annotation" || t == "marker_annotation" {
        let name = n.field("name")?.text();
        if name.is_empty() {
            return None;
        }
        return Some(Decorator {
            name,
            args: args_of(n.field("arguments")),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_keys_keep_the_first_declared_value() {
        let tree = crate::lang::tree::parse(
            "python",
            "f({__proto__: 'p', constructor: {toString: 's'}, nested: {__proto__: 'later'}})",
        )
        .unwrap();
        let list = tree.root().descendants_of_type(&["argument_list"])[0];
        let args = args_of(Some(list));
        let keys = &args[0].keys;
        assert_eq!(keys["__proto__"], "p");
        assert_eq!(keys["constructor"], "{toString: 's'}");
        assert_eq!(keys["toString"], "s");
        assert!(!keys.contains_key("valueOf"));
    }
}
