//! What makes two functions one body: the tokens of the whole function, from its first to its last, with the name it
//! declares replaced by a placeholder and comments and layout left out, with where the parse nests or ends a statement (a
//! line break may do that). Functions nested in it count with their full
//! text. A function that calls itself names itself in its body, so two such functions under different names are two
//! bodies. This is not SymbolFact::body_hash, which answers whether one symbol changed and holds its name.

use skim_core::model::sha256;
use tsrs_ast::{Kind, Node as TsNode, SourceFile};
use tsrs_core::P;

use crate::extract::symbols::{code_tokens, tokens_in};
use crate::extract::util::{children, end, ts5_is_statement};
use crate::lang::tree::Node;

enum Leaf {
    Token(usize, usize),
    /// A token of layout alone that ends a statement.
    Newline(usize, usize),
    Comment(usize, usize),
    /// Where a node of the parse opens (its kind) or closes: indentation or a line break alone may say it.
    /// With the span of the node: only a node inside a function says something about its body.
    Edge(usize, Option<u16>, (usize, usize)),
}

impl Leaf {
    fn span(&self) -> (usize, usize) {
        match *self {
            Leaf::Token(s, e) | Leaf::Newline(s, e) | Leaf::Comment(s, e) => (s, e),
            Leaf::Edge(at, ..) => (at, at),
        }
    }
}

/// Whether a function whose text is raw may have this body: every word of its tokens stands in the text in order, as
/// comments, layout and another name only add to it. It never denies an equal body, so it saves parsing the others.
pub(crate) fn may_hold(raw: &str, tokens: &[String]) -> bool {
    let mut rest = raw;
    tokens
        .iter()
        .filter(|t| !t.starts_with('\u{1}'))
        .flat_map(|t| t.split_whitespace())
        .all(|w| match rest.find(w) {
            Some(i) => {
                rest = &rest[i + w.len()..];
                true
            }
            None => false,
        })
}

pub(super) fn digest(tokens: &[String]) -> String {
    sha256(&tokens.join("\0"))
}

/// The tokens with the name the function declares replaced.
fn unnamed(mut tokens: Vec<String>, name: &str, go_method: bool) -> Vec<String> {
    // a Go method's receiver comes before its name and may use the same word
    let mut head = 0;
    let second = tokens.iter().filter(|t| !t.starts_with('\u{1}')).nth(1);
    if go_method && second.is_some_and(|t| t == "(") {
        head = tokens.iter().position(|t| t == ")").unwrap_or(0);
    }
    if let Some(i) = tokens[head..].iter().position(|t| t == name) {
        tokens[head + i] = "\u{1}name".into();
    }
    tokens
}

/// The tokens of units[from..to]: its leaves in order, and the text a grammar gives no node (the content of some
/// strings).
fn tokens(leaves: &[Leaf], units: &[u16], from: usize, to: usize) -> Vec<String> {
    let text = |a: usize, b: usize| String::from_utf16_lossy(&units[a..b]);
    let mut out: Vec<String> = Vec::new();
    let mut at = from;
    let between = |a: usize, b: usize, out: &mut Vec<String>| {
        if a < b {
            let t = text(a, b);
            if !t.trim().is_empty() {
                out.push(t.trim().to_string());
            }
        }
    };
    let first = leaves.partition_point(|l| l.span().0 < from);
    for l in &leaves[first..] {
        let (s, e) = l.span();
        if s > to || e > to {
            break;
        }
        if let Leaf::Edge(_, _, node) = l
            && (node.0 < from || node.1 > to || *node == (from, to))
        {
            continue;
        }
        between(at, s, &mut out);
        at = at.max(e);
        match l {
            Leaf::Token(..) => out.push(text(s, e)),
            Leaf::Newline(..) => out.push("\n".into()),
            Leaf::Comment(..) => {}
            Leaf::Edge(_, Some(kind), _) => out.push(format!("\u{1}{kind}")),
            Leaf::Edge(_, None, _) => out.push("\u{1}".into()),
        }
    }
    between(at, to, &mut out);
    out
}

fn syntax_leaves(n: Node, out: &mut Vec<Leaf>) {
    let (s, e) = (n.start(), n.end());
    let k = n.kind();
    if k.contains("comment") {
        out.push(Leaf::Comment(s, e));
        return;
    }
    if n.child_count() == 0 {
        if s < e {
            out.push(if !n.is_named() && k.trim().is_empty() {
                Leaf::Newline(s, e)
            } else {
                Leaf::Token(s, e)
            });
        }
        return;
    }
    let from = out.len();
    out.push(Leaf::Edge(s, Some(n.kind_id()), (s, e)));
    for c in n.children() {
        syntax_leaves(c, out);
    }
    if out[from + 1..]
        .iter()
        .all(|l| matches!(l, Leaf::Comment(..)))
    {
        out.remove(from);
    } else {
        out.push(Leaf::Edge(e, None, (s, e)));
    }
}

/// Gives each the body tokens of each (id, name, start, end) of a tree-sitter tree, in its UTF-16 offsets.
pub(super) fn syntax(
    language: &str,
    root: Node,
    functions: &[(String, String, usize, usize)],
    each: &mut dyn FnMut(&str, Vec<String>),
) {
    let mut leaves = Vec::new();
    syntax_leaves(root, &mut leaves);
    for (id, name, s, e) in functions {
        let own = tokens(&leaves, root.source_units(), *s, *e);
        each(id, unnamed(own, name, language == "go"));
    }
}

/// Gives each the body tokens of each (id, name, start, end) of a TS/JS file, in its byte offsets.
pub(super) fn ts(
    sf: P<SourceFile>,
    functions: &[(String, String, usize, usize)],
    each: &mut dyn FnMut(&str, Vec<String>),
) {
    let tokens = code_tokens(sf);
    let mut ends = Vec::new();
    statement_ends(sf.as_node(), &mut ends);
    ends.sort_unstable();
    for (id, name, s, e) in functions {
        let mut at = ends.partition_point(|x| x <= s);
        let mut own = Vec::new();
        for t in tokens_in(&tokens, *s as u32, *e as u32) {
            while ends.get(at).is_some_and(|x| *x <= t.start as usize) {
                own.push("\u{1}".to_string());
                at += 1;
            }
            own.push(t.text.to_string());
        }
        each(id, unnamed(own, name, false));
    }
}

/// Where the statements and class fields of a file end.
fn statement_ends(n: P<TsNode>, out: &mut Vec<usize>) {
    if ts5_is_statement(n) || n.kind() == Kind::PropertyDeclaration {
        out.push(end(n) as usize);
    }
    for c in children(n) {
        statement_ends(c, out);
    }
}
