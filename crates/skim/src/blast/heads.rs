//! The whole heads of definitions, of which the index keeps the first 200 characters and, where the grammar names no
//! body, the first line: read from the text of their file, with the grammar and the queries the index uses, and taken
//! only when the index would hold of them what it holds. Comments are no part of them.

use std::collections::{HashMap, HashSet};

use super::git::FileDiff;
use super::pairs::bare;
use crate::lang::occurrences::range_of;
use crate::lang::tree::Node;
use crate::lang::{is_syntax_language, language_of, specs, tree};
use skim_core::js;
use skim_core::model::SymbolFact;
use skim_core::re;

/// Characters lang::syntax keeps of a signature.
const KEPT: usize = 200;
/// Characters a report shows of one.
const SHOWN: usize = 1000;

/// Whether the index may have cut the signature: one that just fits looks the same.
fn cut(s: &SymbolFact) -> bool {
    is_syntax_language(language_of(&s.file)) && s.signature_len() == KEPT
}

fn has_head(s: &SymbolFact) -> bool {
    is_syntax_language(language_of(&s.file))
        && matches!(s.kind.as_str(), "class" | "function" | "method")
}

/// Whether the head may go on behind what the index holds: it is cut, or it can be the first line of several (see end).
fn open(s: &SymbolFact) -> bool {
    let lines = match language_of(&s.file) {
        Some("kotlin" | "csharp") => has_head(s),
        Some("scala") => s.kind == "class",
        Some("java" | "php" | "go" | "rust" | "swift") => has_head(s) && s.kind != "class",
        _ => false,
    };
    cut(s) || lines && s.range.end_line > s.range.start_line
}

/// Whether the text may tell more of the head than the index: it goes on, or the index may hold a comment or, in
/// Kotlin, a body with it.
fn asks(s: &SymbolFact) -> bool {
    has_head(s) && (open(s) || language_of(&s.file) == Some("kotlin") || commented(s))
}

/// Whether the index may hold a comment with the head.
fn commented(s: &SymbolFact) -> bool {
    ["#", "//", "/*", "--"]
        .iter()
        .any(|c| s.signature.contains(c))
}

/// Whether every bracket of a Rust text is closed in its order. Of one with a string or a character in it this is not
/// told.
fn closed(text: &str) -> bool {
    if text.contains('"') || re!(r"'(\\|.')").test(text) {
        return false;
    }
    let mut open = Vec::new();
    for c in text.replace("->", "").chars() {
        match c {
            '(' => open.push(')'),
            '[' => open.push(']'),
            '<' => open.push('>'),
            '{' => open.push('}'),
            ')' | ']' | '>' | '}' if open.pop() != Some(c) => return false,
            _ => {}
        }
    }
    open.is_empty()
}

/// Whether the index holds the whole heads of the symbols of a Rust file, so that it need not be parsed: those that do
/// not ask, and functions whose body follows what it holds. One without a body can end with "}" too, when its
/// semicolon is missing and a macro in braces is its last type: then a "!" or an open bracket shows it, or what follows
/// is no "{".
fn held(text: &str, symbols: &[&SymbolFact]) -> bool {
    let left: Vec<&SymbolFact> = symbols.iter().copied().filter(|s| asks(s)).collect();
    if left.is_empty() {
        return true;
    }
    let short = |s: &SymbolFact| {
        cut(s)
            || commented(s)
            || s.signature.contains('!')
            || !closed(&s.signature)
            // the text holds what was concealed
            || !s.concealed.is_empty()
    };
    if left.iter().any(|s| short(s)) {
        return false;
    }
    let mut units: Vec<u16> = Vec::with_capacity(text.len());
    units.extend(text.encode_utf16());
    let starts: Vec<usize> = std::iter::once(0)
        .chain((1..=units.len()).filter(|i| units[i - 1] == u16::from(b'\n')))
        .collect();
    let place = |line: i64, col: i64| {
        let start = starts.get(usize::try_from(line - 1).ok()?)?;
        Some(start + usize::try_from(col - 1).ok()?)
    };
    let is = |i: usize, c: u8| units.get(i) == Some(&c.into());
    let past_blanks = |mut i: usize| {
        while units
            .get(i)
            .and_then(|u| char::from_u32((*u).into()))
            .is_some_and(js::is_js_whitespace)
        {
            i += 1;
        }
        i
    };
    // the text of the index has one blank for several
    let followed = |s: &SymbolFact| {
        let mut at = place(s.range.start_line, s.range.start_col)?;
        for u in s.signature.encode_utf16() {
            let blank = u == u16::from(b' ');
            let next = if blank { past_blanks(at) } else { at + 1 };
            if next == at || !blank && units.get(at) != Some(&u) {
                return None;
            }
            at = next;
        }
        let end = place(s.range.end_line, s.range.end_col)?;
        Some(is(past_blanks(at), b'{') && is(end.checked_sub(1)?, b'}'))
    };
    left.iter().all(|s| followed(s) == Some(true))
}

/// Whether two symbols have one signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Same {
    Yes,
    No,
    Unknown,
}

/// By revision and symbol id. What is not in it and may go on is not whole.
#[derive(Default)]
pub struct Heads {
    base: HashMap<String, String>,
    head: HashMap<String, String>,
}

/// The files of a change, at base and at head, whose text tells more of a symbol that the other side has not just so.
pub fn wanted<'d>(
    diffs: &'d [FileDiff],
    base: &[SymbolFact],
    head: &[SymbolFact],
) -> (Vec<&'d str>, Vec<&'d str>) {
    let odd = |of: &[SymbolFact], other: &[SymbolFact]| -> HashSet<String> {
        let there: HashSet<(String, &str)> = other
            .iter()
            .map(|s| (s.mark(), s.body_hash.as_str()))
            .collect();
        of.iter()
            .filter(|s| asks(s))
            .filter(|s| !there.contains(&(s.mark(), s.body_hash.as_str())))
            .map(|s| s.file.clone())
            .collect()
    };
    let (old, new) = (odd(base, head), odd(head, base));
    let (mut at_base, mut at_head) = (Vec::new(), Vec::new());
    for d in diffs {
        let is =
            |p: &Option<String>, of: &HashSet<String>| p.as_ref().is_some_and(|p| of.contains(p));
        if is(&d.old_path, &old) || is(&d.new_path, &new) {
            at_base.extend(d.old_path.as_deref());
            at_head.extend(d.new_path.as_deref());
        }
    }
    (at_base, at_head)
}

impl Heads {
    /// Reads the heads of the symbols of files; text: of a file at base (true) or at head.
    pub fn read(
        files: (&[&str], &[&str]),
        symbols: (&[SymbolFact], &[SymbolFact]),
        text: impl Fn(bool, &str) -> Option<String>,
    ) -> Heads {
        let side = |in_base: bool, files: &[&str], symbols: &[SymbolFact]| {
            let mut out = HashMap::new();
            for f in files {
                let of: Vec<&SymbolFact> = symbols
                    .iter()
                    .filter(|s| s.file == *f && has_head(s))
                    .collect();
                if !of.is_empty()
                    && let (Some(lang), Some(t)) = (language_of(f), text(in_base, f))
                {
                    out.extend(whole(lang, &t, &of));
                }
            }
            out
        };
        Heads {
            base: side(true, files.0, symbols.0),
            head: side(false, files.1, symbols.1),
        }
    }

    fn read_of(&self, in_base: bool, s: &SymbolFact) -> Option<&str> {
        let of = if in_base { &self.base } else { &self.head };
        of.get(&s.id).map(String::as_str)
    }

    /// The signature of a symbol of the base (true) or the head to its end; None when it may go on.
    fn whole<'s>(&'s self, in_base: bool, s: &'s SymbolFact) -> Option<&'s str> {
        self.read_of(in_base, s)
            .or_else(|| (!open(s)).then_some(s.signature.as_str()))
    }

    /// The same without the annotations before it (see pairs::bare).
    pub fn bare<'s>(&'s self, in_base: bool, s: &'s SymbolFact) -> Option<&'s str> {
        bare(self.whole(in_base, s)?, &s.file)
    }

    /// Whether a symbol of the base and one of the head have one signature. A text that was read is never compared with
    /// one of the index: then what the index holds of both is, and where that is equal and one may go on only an equal
    /// text of the symbol settles it.
    pub fn same(&self, b: &SymbolFact, h: &SymbolFact) -> Same {
        let equal = match (self.read_of(true, b), self.read_of(false, h)) {
            (Some(b), Some(h)) => b == h,
            _ if !b.same_signature(h) => false,
            _ if !open(b) && !open(h) => true,
            _ if !b.body_hash.is_empty() && b.body_hash == h.body_hash => true,
            // the text of a field is its signature
            _ if b.kind == "field" && h.kind == "field" => false,
            _ => return Same::Unknown,
        };
        if equal { Same::Yes } else { Same::No }
    }

    /// The signatures of a symbol for a report; where it is not known whether they are equal, what the index holds.
    pub fn shown_both(
        &self,
        before: Option<&SymbolFact>,
        after: Option<&SymbolFact>,
    ) -> (Option<String>, Option<String>) {
        if let (Some(b), Some(h)) = (before, after)
            && self.same(b, h) == Same::Unknown
        {
            let of = |s: &SymbolFact| Some(format!("{} ...", s.signature));
            return (of(b), of(h));
        }
        (
            before.map(|b| self.shown(true, b)),
            after.map(|h| self.shown(false, h)),
        )
    }

    /// A signature for a report, with a sign when it goes on. Of one that was not read this is known where the index cut
    /// it or a bracket is open; a clause on the next line ("throws", "where") is not seen, and it is shown as it is.
    pub fn shown(&self, in_base: bool, s: &SymbolFact) -> String {
        match self.whole(in_base, s) {
            Some(t) if js::utf16_len(t) <= SHOWN => t.to_string(),
            Some(t) => format!("{} ...", js::slice_utf16(t, 0, SHOWN)),
            None if cut(s)
                || s.signature.matches('(').count() > s.signature.matches(')').count() =>
            {
                format!("{} ...", s.signature)
            }
            None => s.signature.clone(),
        }
    }
}

/// Where the head of a definition without a body field ends: at a body the grammar gives no name, or with the definition
/// when it really has none. None when this list does not tell it, or when the body decides the type.
fn end(lang: &str, node: &Node) -> Option<usize> {
    match (lang, node.kind()) {
        ("kotlin", "function_declaration" | "class_declaration" | "object_declaration") => {
            let children = node.children();
            let body = children
                .iter()
                .find(|c| matches!(c.kind(), "function_body" | "class_body" | "enum_class_body"));
            let expression = body.is_some_and(|b| {
                b.kind() == "function_body" && b.child(0).is_some_and(|c| c.kind() == "=")
            });
            // the type before the name is the receiver's
            let typed = children
                .iter()
                .skip_while(|c| c.kind() != "function_value_parameters")
                .any(|c| c.kind() == ":");
            // such an expression decides what a caller gets, and no text says what that is
            (!expression || typed).then(|| body.map_or(node.end(), |b| b.start()))
        }
        ("java" | "csharp" | "php", "method_declaration")
        | ("go", "method_elem" | "function_declaration" | "method_declaration")
        | ("rust", "function_signature_item")
        | (
            "csharp",
            "record_declaration"
            | "class_declaration"
            | "struct_declaration"
            | "interface_declaration",
        )
        | ("scala", "class_definition" | "trait_definition" | "object_definition")
        | ("swift", "protocol_function_declaration" | "init_declaration") => Some(node.end()),
        _ => None,
    }
}

/// The text of a node up to an end, without its comments. One that stands inside a line takes with it the blanks that
/// were put around it.
fn without_comments(node: &Node, end: usize) -> String {
    fn comments(n: &Node, end: usize, out: &mut Vec<(usize, usize)>) {
        if n.start() >= end {
        } else if n.kind().contains("comment") {
            out.push((n.start(), n.end().min(end)));
        } else {
            n.children().iter().for_each(|c| comments(c, end, out));
        }
    }
    let mut found = Vec::new();
    comments(node, end, &mut found);
    let mut out = String::new();
    let mut at = node.start();
    for (from, to) in found {
        out.push_str(&node.source_slice(at, from));
        at = to;
        // only the blanks behind it and the sign after them: a head may hold many comments
        let units = node.source_units();
        let mut rest = char::decode_utf16(units[to..end.min(units.len()).max(to)].iter().copied())
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER));
        let mut blank = String::new();
        let next = rest.find(|c| {
            let is = c.is_whitespace();
            if is {
                blank.push(*c);
            }
            !is
        });
        let before = out.trim_end_matches(|c: char| c != '\n' && c.is_whitespace());
        if blank.contains('\n') || before.ends_with('\n') {
            continue;
        }
        let spaced = !blank.is_empty() || before.len() < out.len();
        let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let apart = spaced
            && !before.ends_with(['(', '[', '<'])
            && !next.is_some_and(|c| matches!(c, ',' | ')' | ']' | '>' | ';' | ':'))
            || word(before.chars().next_back()) && word(next);
        out.truncate(before.len());
        if apart {
            out.push(' ');
        }
        at += js::utf16_len(&blank);
    }
    out.push_str(&node.source_slice(at.min(end), end));
    out
}

/// The heads of symbols of one file by id. One of which the index would hold something else, that could be two, or whose
/// end is not known is left out.
fn whole(lang: &str, text: &str, symbols: &[&SymbolFact]) -> HashMap<String, String> {
    if lang == "rust" && held(text, symbols) {
        return symbols
            .iter()
            .map(|s| (s.id.clone(), s.signature.clone()))
            .collect();
    }
    let mut out = HashMap::new();
    let (Some(spec), Ok(t)) = (specs::try_spec(lang), tree::parse(lang, text)) else {
        return out;
    };
    let place = |s: &SymbolFact| (s.range.start_line, s.range.start_col);
    // what the index holds, and the head
    let mut at: HashMap<(i64, i64), Vec<(String, Option<String>)>> =
        symbols.iter().map(|s| (place(s), Vec::new())).collect();
    let tidy = |text: &str| {
        let text = js::collapse_ws(text);
        js::trim(&re!("[{:]$").replace_first(&text, "")).to_string()
    };
    for m in tree::query(lang, spec.definitions).matches(t.root()) {
        let Some(node) = m
            .iter()
            .find(|c| matches!(c.name, "class" | "function"))
            .map(|c| c.node)
        else {
            continue;
        };
        let r = range_of(&node);
        let Some(heads) = at.get_mut(&(r.start_line, r.start_col)) else {
            continue;
        };
        let text = node.text();
        let (held, end) = match node.field(spec.body_field) {
            Some(b) => (
                js::slice_utf16(&text, 0, b.start() - node.start()),
                Some(b.start()),
            ),
            None if m.iter().any(|c| c.name == "body") => (text, Some(node.end())),
            None => (
                text.split('\n').next().unwrap_or_default().to_string(),
                end(lang, &node),
            ),
        };
        let found = (
            js::slice_utf16(&tidy(&held), 0, KEPT),
            end.map(|e| tidy(&without_comments(&node, e))),
        );
        if !heads.contains(&found) {
            heads.push(found);
        }
    }
    for s in symbols {
        let mut fit = at[&place(s)].iter().filter(|h| s.signed(&h.0));
        if let (Some((_, Some(h))), None) = (fit.next(), fit.next()) {
            out.insert(s.id.clone(), h.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use skim_core::model::Range;

    fn symbol(signature: &str, hash: &str) -> SymbolFact {
        SymbolFact {
            id: "m.py#run".into(),
            kind: "function".into(),
            name: "run".into(),
            file: "m.py".into(),
            range: Range {
                start_line: 1,
                start_col: 1,
                end_line: 2,
                end_col: 9,
            },
            exported: true,
            signature: js::slice_utf16(signature, 0, KEPT),
            body_hash: hash.into(),
            decorators: vec![],
            concealed: String::new(),
        }
    }

    fn long(last: &str) -> String {
        format!("def run({}{last})", "a_parameter, ".repeat(20))
    }

    fn heads(b: (&SymbolFact, Option<String>), h: (&SymbolFact, Option<String>)) -> Heads {
        let files: &[&str] = &["m.py"];
        Heads::read(
            (files, files),
            (std::slice::from_ref(b.0), std::slice::from_ref(h.0)),
            |in_base, _| if in_base { b.1.clone() } else { h.1.clone() },
        )
    }

    fn file(head: &str) -> Option<String> {
        Some(format!("{head}:\n    return 1\n"))
    }

    /// A symbol that never went through the reading counts as cut, also when both sides look the same.
    #[test]
    fn a_cut_signature_that_was_not_read_is_not_whole() {
        let none = Heads::default();
        let (b, h) = (symbol(&long("x"), "1"), symbol(&long("y"), "2"));
        assert_eq!(b.signature, h.signature);
        assert_eq!(none.same(&b, &h), Same::Unknown);
        assert_eq!(none.bare(true, &b), None);
        assert!(none.shown(true, &b).ends_with(" ..."));
        // the text of the symbol is the same, its head with it
        assert_eq!(none.same(&b, &symbol(&long("x"), "1")), Same::Yes);
        // a short one is whole as it is
        let short = symbol("def run(a)", "1");
        assert_eq!(none.bare(true, &short), Some("def run(a)"));
        assert_eq!(none.same(&short, &symbol("def run(a)", "2")), Same::Yes);
    }

    /// One side read, the other not: what the index holds is compared, never a whole text with a cut one.
    #[test]
    fn a_whole_head_is_not_compared_with_a_cut_one() {
        let (b, h) = (symbol(&long("x"), "1"), symbol(&long("x"), "2"));
        let one = heads((&b, None), (&h, file(&long("x"))));
        assert_eq!(one.same(&b, &h), Same::Unknown);
        assert_eq!(one.same(&b, &symbol(&long("x"), "1")), Same::Yes);
        assert_eq!(one.same(&symbol("def run(a)", "1"), &h), Same::No);
        let both = heads((&b, file(&long("x"))), (&h, file(&long("x"))));
        assert_eq!(both.same(&b, &h), Same::Yes);
        let y = symbol(&long("y"), "2");
        let both = heads((&b, file(&long("x"))), (&y, file(&long("y"))));
        assert_eq!(both.same(&b, &y), Same::No);
        assert_eq!(both.shown(false, &y), long("y"));
    }

    /// A text that is not the one the index read gives no head.
    #[test]
    fn a_head_that_does_not_begin_as_the_index_says_is_not_taken() {
        let s = symbol(&long("x"), "1");
        for text in [
            format!(
                "def run(b, {}x):\n    return 1\n",
                "a_parameter, ".repeat(20)
            ),
            format!("\n{}:\n    return 1\n", long("x")),
            String::new(),
        ] {
            assert_eq!(heads((&s, Some(text)), (&s, None)).bare(true, &s), None);
        }
    }

    /// The check against the index comes first, with the comments in; then they go, before the last colon does.
    #[test]
    fn comments_go_after_the_check_and_before_the_tidying() {
        let head = |signature: &str, text: &str| {
            let s = symbol(signature, "1");
            heads((&s, Some(text.into())), (&s, None))
                .read_of(true, &s)
                .map(str::to_string)
        };
        let plain = head("def run(a, b)", "def run(a, b):\n    return 1\n");
        assert_eq!(plain.as_deref(), Some("def run(a, b)"));
        assert_eq!(
            head("def run(a, b): # x", "def run(a, b):  # x\n    return 1\n"),
            plain
        );
        // the index holds another text: nothing is taken
        assert_eq!(
            head("def run(a, b)", "def run(a, b):  # x\n    return 1\n"),
            None
        );
        // a comment sign in a string is no comment
        let text = "def run(a, b=\"# x\"):\n    return 1\n";
        let kept = "def run(a, b=\"# x\")";
        assert_eq!(head(kept, text).as_deref(), Some(kept));
    }

    /// A comment inside a line leaves the line as if it had never stood there.
    #[test]
    fn a_comment_inside_a_line_leaves_no_blank() {
        let mut s = symbol("", "1");
        (s.id, s.file) = ("m.rs#run".into(), "m.rs".into());
        for head in [
            "pub fn run(/* x */ a: i32, b: i32) -> i32",
            "pub fn run(a: i32 /* x */, b: i32) -> i32",
            "pub fn run(a: i32, /* x */ b: i32) -> i32",
            "pub fn run(a: i32, b: i32 /* x */) -> i32",
            "pub fn run(a: i32, b: i32)/* x */ -> i32",
            "pub fn/* x */run(a: i32, b: i32) -> i32",
            "pub fn run(a: i32, b: i32) -> i32 /* x */",
        ] {
            s.signature = head.into();
            let got = whole("rust", &format!("{head} {{\n    a\n}}\n"), &[&s]);
            assert_eq!(
                got.get(&s.id).map(String::as_str),
                Some("pub fn run(a: i32, b: i32) -> i32"),
                "{head}"
            );
        }
        for (head, want) in [
            ("fn f(a: [/* x */ u8; 3])", "fn f(a: [u8; 3])"),
            ("fn f(a: X</* x */ u8>)", "fn f(a: X<u8>)"),
            ("fn f(a: [u8; 3 /* x */])", "fn f(a: [u8; 3])"),
            ("fn f(a: X<u8 /* x */>)", "fn f(a: X<u8>)"),
            ("fn f(a: [u8 /* x */; 3])", "fn f(a: [u8; 3])"),
            ("fn f(a /* x */: i32)", "fn f(a: i32)"),
            // a blank before it alone, and a line end
            ("fn f() -> /* x */&'static str", "fn f() -> &'static str"),
            ("fn f(\n    /* x */ a: i32,\n)", "fn f( a: i32, )"),
        ] {
            s.signature = js::collapse_ws(head);
            let got = whole("rust", &format!("{head} {{\n}}\n"), &[&s]);
            assert_eq!(got.get(&s.id).map(String::as_str), Some(want), "{head}");
        }
    }

    /// A declaration that may go on below its first line and was not read is not whole, however short it is.
    #[test]
    fn a_first_line_that_was_not_read_is_not_whole() {
        let mut b = symbol("int run(", "1");
        (b.id, b.file) = ("M.java#M.run".into(), "M.java".into());
        let mut h = b.clone();
        h.body_hash = "2".into();
        let none = Heads::default();
        assert_eq!(none.same(&b, &h), Same::Unknown);
        assert_eq!(none.bare(true, &b), None);
        let (x, y) = none.shown_both(Some(&b), Some(&h));
        assert_eq!(
            (x.as_deref(), y.as_deref()),
            (Some("int run( ..."), Some("int run( ..."))
        );
        // on one line it is all there is
        (b.range.end_line, h.range.end_line) = (1, 1);
        assert_eq!(none.same(&b, &h), Same::Yes);
    }

    /// A Rust definition in its file and what the index holds of it.
    fn rust(before: &str, node: &str, after: &str, held: &str) -> (String, SymbolFact) {
        let end = |t: &str| {
            let last = t.rsplit('\n').next().unwrap_or_default();
            let line = t.matches('\n').count() as i64 + 1;
            (line, js::utf16_len(last) as i64 + 1)
        };
        let mut s = symbol(held, "1");
        (s.id, s.file) = ("m.rs#f".into(), "m.rs".into());
        (s.range.start_line, s.range.start_col) = end(before);
        (s.range.end_line, s.range.end_col) = end(&format!("{before}{node}"));
        (format!("{before}{node}{after}"), s)
    }

    /// Without its semicolon a declaration can end with "}" as a function with a body does, and the index holds only
    /// its first line.
    #[test]
    fn a_rust_head_is_read_to_its_end() {
        let long = "a_parameter: i32, ".repeat(20);
        let long = long.trim_end();
        let t = "trait T { ";
        let twice = "fn f(a: X) {} trait T { ";
        let shifted = format!("/*{}*/ {twice}", "\u{e9}".repeat(twice.len()));
        for (before, node, held, head) in [
            // the index holds it to its body
            (
                "",
                "fn f<T>(a: T)\nwhere\n    T: Copy,\n{\n}",
                "fn f<T>(a: T) where T: Copy,",
                "",
            ),
            (
                "trait T { /* \u{1f600} */ ",
                "fn f(\n    a: i32,\n) -> i32 {\n    a\n}",
                "fn f( a: i32, ) -> i32",
                "",
            ),
            (
                "",
                "fn f<const N: usize>(\n    a: [u8; N],\n) -> X<{ N }> {\n}",
                "fn f<const N: usize>( a: [u8; N], ) -> X<{ N }>",
                "",
            ),
            (
                "",
                "fn f<'a>(a: impl Fn(&'a i32) -> i32) {\n}",
                "fn f<'a>(a: impl Fn(&'a i32) -> i32)",
                "",
            ),
            ("", "fn f() -> ! {\n    g()\n}", "fn f() -> !", ""),
            // or only its first line
            (
                t,
                "fn f(\n    a: i32,\n) -> i32;",
                "fn f(",
                "fn f( a: i32, ) -> i32;",
            ),
            (
                "extern \"C\" { ",
                "fn f(\n    a: i32,\n);",
                "fn f(",
                "fn f( a: i32, );",
            ),
            (
                t,
                "fn f(a: i32)\n    -> [u8; { 3 }]",
                "fn f(a: i32)",
                "fn f(a: i32) -> [u8; { 3 }]",
            ),
            (
                t,
                "fn f(\n    a: i32\n) -> m!{ i32 }",
                "fn f(",
                "fn f( a: i32 ) -> m!{ i32 }",
            ),
            (
                t,
                "fn f(a: i32)\n    -> m!{ i32 }",
                "fn f(a: i32)",
                "fn f(a: i32) -> m!{ i32 }",
            ),
            (
                t,
                "fn f(a: i32) -> m!\n{ i32 }",
                "fn f(a: i32) -> m!",
                "fn f(a: i32) -> m! { i32 }",
            ),
            (
                t,
                "fn f(a: i32) -> m!{ a\n{ b } }",
                "fn f(a: i32) -> m!{ a",
                "fn f(a: i32) -> m!{ a { b } }",
            ),
            (
                t,
                "fn f(a: i32) -> m!{ '}'\n{ b } }",
                "fn f(a: i32) -> m!{ '}'",
                "fn f(a: i32) -> m!{ '}' { b } }",
            ),
            (
                t,
                "fn f() -> fn(X<\n{ 3 }>) -> m!{ i32 }",
                "fn f() -> fn(X<",
                "fn f() -> fn(X< { 3 }>) -> m!{ i32 }",
            ),
            (
                t,
                "fn f() where X<[u8; 1 > 2],\n{ 3 }>: Fn() -> m!{ i32 }",
                "fn f() where X<[u8; 1 > 2],",
                "fn f() where X<[u8; 1 > 2], { 3 }>: Fn() -> m!{ i32 }",
            ),
            (
                t,
                "fn f() where X<{ 1 > 2 },\n{ 3 }>: Fn() -> m!{ i32 }",
                "fn f() where X<{ 1 > 2 },",
                "fn f() where X<{ 1 > 2 }, { 3 }>: Fn() -> m!{ i32 }",
            ),
            (
                t,
                "fn f() where X<[u8; ']' > 2],\n{ 3 }>: Fn() -> m!{ i32 }",
                "fn f() where X<[u8; ']' > 2],",
                "fn f() where X<[u8; ']' > 2], { 3 }>: Fn() -> m!{ i32 }",
            ),
            (
                t,
                "fn f() where X<{ match \"}>\"\n{ _ => 3 } }>: Fn() -> m!{ i32 }",
                "fn f() where X<{ match \"}>\"",
                "fn f() where X<{ match \"}>\" { _ => 3 } }>: Fn() -> m!{ i32 }",
            ),
            (
                t,
                "fn f() where X<fn() -> u8,\n{ 3 }>: Fn() -> m!{ i32 }",
                "fn f() where X<fn() -> u8,",
                "fn f() where X<fn() -> u8, { 3 }>: Fn() -> m!{ i32 }",
            ),
            // the same text with a body stands before it: on its line, there behind signs of two bytes, on another line
            (
                twice,
                "fn f(a: X)\n-> m!{ i32 }",
                "fn f(a: X)",
                "fn f(a: X) -> m!{ i32 }",
            ),
            (
                &shifted,
                "fn f(a: X)\n-> m!{ i32 }",
                "fn f(a: X)",
                "fn f(a: X) -> m!{ i32 }",
            ),
            (
                "fn f(a: X) {}\ntrait T {\n",
                "fn f(a: X)\n-> m!{ i32 }",
                "fn f(a: X)",
                "fn f(a: X) -> m!{ i32 }",
            ),
            // or a comment with it, or not all for its length
            (
                "",
                "fn f(\n    a: i32, // one\n) {\n}",
                "fn f( a: i32, // one )",
                "fn f( a: i32, )",
            ),
            (
                "",
                &format!("fn f(\n    {long}\n) {{\n}}"),
                &format!("fn f( {long} )"),
                &format!("fn f( {long} )"),
            ),
        ] {
            let after = if before.is_empty() { "\n" } else { " }\n" };
            let (text, s) = rust(before, node, after, held);
            let got = whole("rust", &text, &[&s]);
            let head = if head.is_empty() { held } else { head };
            assert_eq!(got.get(&s.id).map(String::as_str), Some(head), "{text}");
        }
        // a file that says something else than the index
        let (text, s) = rust("", "fn f(\n    a: i32,\n) {\n}", "\n", "fn f( a: i64, )");
        assert_eq!(whole("rust", &text, &[&s]).get(&s.id), None);
        // a function the index holds whole says nothing of the other one in its file
        let g = "fn g(\n    a: i32,\n) {\n}";
        for (node, held, head) in [
            (
                "fn f(a: i32)\n-> m!{ i32 }",
                "fn f(a: i32)",
                "fn f(a: i32) -> m!{ i32 }",
            ),
            (
                "fn f() where X<[u8; 1 > 2],\n{ 3 }>: Fn() -> m!{ i32 }",
                "fn f() where X<[u8; 1 > 2],",
                "fn f() where X<[u8; 1 > 2], { 3 }>: Fn() -> m!{ i32 }",
            ),
        ] {
            for (before_f, after_f, before_g) in [
                (format!("{g}\n{t}"), " }\n".to_string(), String::new()),
                (
                    t.to_string(),
                    format!(" }}\n{g}\n"),
                    format!("{t}{node} }}\n"),
                ),
            ] {
                let (text, f) = rust(&before_f, node, &after_f, held);
                let (_, mut s) = rust(&before_g, g, "", "fn g( a: i32, )");
                s.id = "m.rs#g".into();
                let got = whole("rust", &text, &[&f, &s]);
                assert_eq!(got.get(&f.id).map(String::as_str), Some(head), "{text}");
                assert_eq!(got.get(&s.id), Some(&s.signature), "{text}");
            }
        }
    }

    /// A lifetime is no character, and an arrow closes nothing.
    #[test]
    fn brackets_close_in_their_order() {
        for t in [
            "fn f<'a, 'b: 'a>(a: &'a [u8; 3], b: X<'b>) -> Y<{ N }>",
            "fn f<'a,'b>(a: impl Fn(&'a str) -> &'b str)",
            "fn f<T>(a: T) where T: X<'static>,",
        ] {
            assert!(closed(t), "{t}");
        }
        for t in [
            "fn f(",
            "fn f() -> X<",
            "fn f() where X<[u8; 1 > 2],",
            "fn f() where X<{ 1 > 2 },",
            "fn f(a: [u8; 'x'])",
            "fn f(a: [u8; b']'])",
            r"fn f(a: [u8; '\n'])",
            r"fn f(a: [u8; '\''])",
            r"fn f(a: [u8; '\u{5d}'])",
            "fn f(a: X<\"]\">)",
            "fn f() where X<{ match \"}>\"",
            "fn f() where X<fn() -> u8,",
        ] {
            assert!(!closed(t), "{t}");
        }
    }

    /// The sign says that a text goes on: not behind one that ends, though it was not read again.
    #[test]
    fn a_head_that_looks_complete_is_shown_without_a_sign() {
        let mut s = symbol("pub fn run(a: i32) -> i32", "1");
        (s.id, s.file) = ("m.rs#run".into(), "m.rs".into());
        let none = Heads::default();
        let whole = Some("pub fn run(a: i32) -> i32".to_string());
        assert_eq!(none.shown_both(Some(&s), Some(&s)), (whole.clone(), whole));
        s.signature = "fn run(".into();
        assert_eq!(none.shown(true, &s), "fn run( ...");
        // where it is not known whether they are equal, both have it
        s.signature = "fn run(a: i32) -> i32;".into();
        let mut h = s.clone();
        h.body_hash = "2".into();
        let (x, y) = none.shown_both(Some(&s), Some(&h));
        assert!(x.unwrap().ends_with(" ...") && y.unwrap().ends_with(" ..."));
    }
}
