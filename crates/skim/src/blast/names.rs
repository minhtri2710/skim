//! Which names a file gives to its users, one table per file and revision: re-exports, what binds a name, __all__ and
//! the conditions of Rust items. The index says which symbol a statement imports; the text says under what name, and
//! whether always. TypeScript and JavaScript are read from their syntax tree (exports.rs), Python and Rust from text.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::exports::Exports;
use crate::lang::is_typescript_family;
use skim_core::js;
use skim_core::model::MODULE_NAME;

/// The text of a file with what is not code blanked; every form keeps the offsets of the text.
struct Source {
    raw: String,
    /// Without comments.
    code: String,
    /// Without comments and what stands in strings.
    mask: String,
    /// Where each line starts.
    starts: Vec<usize>,
    /// Brackets open before each byte.
    depth: Vec<u16>,
}

/// The byte offset of an offset a match gives, which counts UTF-16 units.
fn byte(text: &str, unit: usize) -> usize {
    let mut seen = 0;
    for (i, c) in text.char_indices() {
        if seen >= unit {
            return i;
        }
        seen += c.len_utf16();
    }
    text.len()
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

impl Source {
    fn new(lines: &[String], lang: Option<&str>) -> Source {
        let raw = lines.join("\n");
        let (code, mask) = blank(&raw, lang);
        let mut starts = vec![0];
        starts.extend(raw.match_indices('\n').map(|(i, _)| i + 1));
        let mut depth = Vec::with_capacity(mask.len() + 1);
        let mut open = 0u16;
        for b in mask.bytes() {
            depth.push(open);
            match b {
                b'(' | b'[' | b'{' => open = open.saturating_add(1),
                b')' | b']' | b'}' => open = open.saturating_sub(1),
                _ => {}
            }
        }
        depth.push(open);
        Source {
            raw,
            code,
            mask,
            starts,
            depth,
        }
    }

    fn line(&self, at: usize) -> i64 {
        self.starts.partition_point(|s| *s <= at) as i64
    }

    /// Line and column as the index counts them.
    fn place(&self, at: usize) -> (i64, i64) {
        let line = self.line(at);
        let start = self.starts[line as usize - 1];
        (line, js::utf16_len(&self.raw[start..at]) as i64 + 1)
    }

    /// The end of the line an offset stands on.
    fn eol(&self, at: usize) -> usize {
        self.mask[at..]
            .find('\n')
            .map_or(self.mask.len(), |i| at + i)
    }

    /// Where a word of the code stands.
    fn words<'a>(&'a self, word: &'a str) -> impl Iterator<Item = usize> + 'a {
        let b = self.mask.as_bytes();
        self.mask
            .match_indices(word)
            .map(|(i, _)| i)
            .filter(move |i| {
                (*i == 0 || !is_word(b[i - 1]))
                    && b.get(i + word.len()).is_none_or(|c| !is_word(*c))
            })
    }

    fn has(&self, word: &str) -> bool {
        self.words(word).next().is_some()
    }

    /// The bracket that closes the one at an offset, or the end.
    fn closing(&self, open: usize) -> usize {
        let inner = self.depth[open] + 1;
        (open + 1..self.mask.len())
            .find(|i| {
                self.depth[*i] == inner && matches!(self.mask.as_bytes()[*i], b')' | b']' | b'}')
            })
            .unwrap_or(self.mask.len())
    }

    /// The start of the character an offset stands in.
    fn floor(&self, mut at: usize) -> usize {
        while !self.raw.is_char_boundary(at) {
            at -= 1;
        }
        at
    }
}

/// The text without comments, and without comments and the contents of strings.
fn blank(raw: &str, lang: Option<&str>) -> (String, String) {
    let s = raw.as_bytes();
    let (mut code, mut mask) = (s.to_vec(), s.to_vec());
    let parts = if lang == Some("python") {
        python_blanks(s)
    } else {
        rust_blanks(raw)
    };
    for b in parts {
        for v in if b.comment {
            vec![&mut code, &mut mask]
        } else {
            vec![&mut mask]
        } {
            for c in &mut v[b.from..b.to] {
                if *c != b'\n' {
                    *c = b' ';
                }
            }
        }
    }
    let text = |v: Vec<u8>| String::from_utf8(v).expect("only whole characters are blanked");
    (text(code), text(mask))
}

/// What is no code: a comment, or what stands inside a string.
struct Blank {
    from: usize,
    to: usize,
    comment: bool,
}

fn inside(from: usize, to: usize) -> Blank {
    Blank {
        from,
        to: to.max(from),
        comment: false,
    }
}

fn line_comment(s: &[u8], from: usize) -> Blank {
    let end = s[from..].iter().position(|b| *b == b'\n');
    Blank {
        from,
        to: end.map_or(s.len(), |i| from + i),
        comment: true,
    }
}

fn python_blanks(s: &[u8]) -> Vec<Blank> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'#' => {
                let b = line_comment(s, i);
                i = b.to;
                out.push(b);
            }
            // a quote that nothing closes is left as it is
            b'"' | b'\'' => i = python_string(s, i, &mut out, 0).unwrap_or(i + 1),
            _ => i += 1,
        }
    }
    out
}

/// Strings inside the fields of a string that are followed.
const NESTED: usize = 50;

/// Reads the string whose quote stands at an offset; returns where the code goes on. The fields of an f-string are code.
fn python_string(s: &[u8], at: usize, out: &mut Vec<Blank>, nested: usize) -> Option<usize> {
    let letters = s[..at]
        .iter()
        .rev()
        .take(3)
        .take_while(|b| is_word(**b))
        .count();
    let prefix = String::from_utf8_lossy(&s[at - letters..at]).to_lowercase();
    let known = ["f", "t", "fr", "rf", "tr", "rt"].contains(&prefix.as_str());
    let raw = prefix.contains('r');
    let before = out.len();
    if known && nested < NESTED {
        if let Some(end) = python_text(s, at, Some(raw), out, nested) {
            return Some(end);
        }
        out.truncate(before);
    }
    python_text(s, at, None, out, nested)
}

/// fields: whether the string has fields, and whether it is raw then.
fn python_text(
    s: &[u8],
    at: usize,
    fields: Option<bool>,
    out: &mut Vec<Blank>,
    nested: usize,
) -> Option<usize> {
    let quotes = [s[at]; 3];
    let long = s[at..].starts_with(&quotes);
    let quote = if long { &quotes[..] } else { &quotes[..1] };
    let mut i = at + quote.len();
    let mut from = i;
    while i < s.len() {
        let next = s.get(i + 1).copied();
        if s[i..].starts_with(quote) {
            out.push(inside(from, i));
            return Some(i + quote.len());
        }
        match (s[i], fields) {
            (b'\n', _) if !long => return None,
            // a name in braces: "\N{DASH}"
            (b'\\', Some(false)) if s[i + 1..].starts_with(b"N{") => {
                i += s[i..].iter().position(|b| *b == b'}')? + 1;
            }
            (b'\\', Some(_)) if matches!(next, Some(b'{' | b'}')) => i += 1,
            (b'\\', _) => i += 2,
            (b'{', Some(_)) if next == Some(b'{') => i += 2,
            (b'{', Some(_)) => {
                out.push(inside(from, i));
                from = python_field(s, i + 1, out, nested + 1)? + 1;
                i = from;
            }
            _ => i += 1,
        }
    }
    // an open long string goes to the end of the file
    (long && fields.is_none()).then(|| {
        out.push(inside(from.min(s.len()), s.len()));
        s.len()
    })
}

/// Reads a field from behind its bracket; returns the offset of the closing one.
fn python_field(s: &[u8], mut i: usize, out: &mut Vec<Blank>, nested: usize) -> Option<usize> {
    let mut open = 0usize;
    loop {
        match *s.get(i)? {
            b'"' | b'\'' => i = python_string(s, i, out, nested)?,
            b'#' => {
                let b = line_comment(s, i);
                i = b.to;
                out.push(b);
            }
            b'}' if open == 0 => return Some(i),
            b':' if open == 0 => break,
            b'(' | b'[' | b'{' => {
                open += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                open = open.checked_sub(1)?;
                i += 1;
            }
            _ => i += 1,
        }
    }
    // the format is text again, with fields of its own
    let mut from = i + 1;
    i = from;
    loop {
        match *s.get(i)? {
            b'}' => {
                out.push(inside(from, i));
                return Some(i);
            }
            b'{' if nested < NESTED => {
                out.push(inside(from, i));
                from = python_field(s, i + 1, out, nested + 1)? + 1;
                i = from;
            }
            b'\n' | b'{' => return None,
            _ => i += 1,
        }
    }
}

fn rust_blanks(raw: &str) -> Vec<Blank> {
    let s = raw.as_bytes();
    // the closing quote; None when the line ends first and the string may not go on
    let close = |from: usize, quote: u8, lines: bool| {
        let mut i = from;
        while i < s.len() {
            match s[i] {
                b'\\' => i += 2,
                c if c == quote => return Some(i),
                b'\n' if !lines => return None,
                _ => i += 1,
            }
        }
        None
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if s[i..].starts_with(b"//") {
            let b = line_comment(s, i);
            i = b.to;
            out.push(b);
            continue;
        }
        if s[i..].starts_with(b"/*") {
            let (from, mut open) = (i, 1);
            i += 2;
            while open > 0 && i < s.len() {
                if s[i..].starts_with(b"*/") {
                    open -= 1;
                    i += 2;
                } else if s[i..].starts_with(b"/*") {
                    open += 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            i = i.min(s.len());
            out.push(Blank {
                from,
                to: i,
                comment: true,
            });
            continue;
        }
        // from and to: what is inside the quotes; after: where the code goes on
        let mut string: Option<(usize, usize, usize)> = None;
        // r"", br"" and cr"" have no escapes
        let word = |n: usize| i >= n && is_word(s[i - n]);
        if c == b'r' && (!word(1) || matches!(s[i - 1], b'b' | b'c') && !word(2)) {
            let marks = s[i + 1..].iter().take_while(|b| **b == b'#').count();
            if s.get(i + 1 + marks) == Some(&b'"') {
                let from = i + 2 + marks;
                let end = raw[from..]
                    .find(&format!("\"{}", "#".repeat(marks)))
                    .map_or(s.len(), |n| from + n);
                string = Some((from, end, end + 1 + marks));
            }
        } else if c == b'"' {
            let end = close(i + 1, b'"', true).unwrap_or(s.len());
            string = Some((i + 1, end, end + 1));
        } else if c == b'\'' {
            // a lifetime has no closing quote after one character
            let one = raw[i + 1..].chars().next().map_or(0, char::len_utf8);
            if s.get(i + 1) == Some(&b'\\') {
                string = close(i + 1, b'\'', false).map(|e| (i + 1, e, e + 1));
            } else if s.get(i + 1 + one) == Some(&b'\'') {
                string = Some((i + 1, i + 1 + one, i + 2 + one));
            }
        }
        i = match string {
            Some((from, to, after)) => {
                out.push(inside(from.min(s.len()), to));
                after.min(s.len())
            }
            None => i + 1,
        };
    }
    out
}

/// A name a file passes on from another one.
#[derive(Clone, Debug, PartialEq)]
pub struct Reexport {
    /// The name users see; "*" for all of the other file.
    pub name: String,
    /// The symbol, or what the statement names when the index has no symbol of it.
    pub of: String,
    pub line: i64,
    pub type_only: bool,
    /// Visible only inside the crate.
    pub inner: bool,
    /// Whether the statement always holds: at the top level and under no condition.
    pub sure: bool,
    /// TypeScript and JavaScript: the file of the project it names, and the name it takes there.
    pub via: Option<(String, String)>,
    /// Rust: the module or enum inside the file that "*" opens, or that holds the name: inner::Kind.
    pub item: Option<String>,
    /// Rust: the #[cfg] that hold where the statement stands.
    pub conditions: BTreeSet<String>,
}

/// What the index knows of the imports of one file: symbols by line and column, modules by line.
#[derive(Default)]
pub struct Imports {
    pub symbols: HashMap<(i64, i64), String>,
    pub modules: HashMap<i64, Vec<String>>,
    /// Modules by line and specifier.
    pub specs: HashMap<(i64, String), String>,
}

/// A statement of a Python file outside its functions and classes, or one that is a function or class.
struct Stmt {
    from: usize,
    to: usize,
    /// At the top level, under no condition.
    sure: bool,
    /// The branches it stands in, from the outside in: the chain (if, elif, else) and which arm of it.
    at: Vec<(usize, usize)>,
}

/// A branch of a Python statement: the word that opens it, and whether it is for the program only, not for importers.
struct Arm {
    word: String,
    main: bool,
}

/// What a statement of a Python module does with a name of it.
enum Flow {
    /// A def, class or import of the name.
    Gives,
    /// The name is handed to a call and gets its result: run = cache(run).
    Keeps,
    Set(String),
    Gone,
    Star,
    Raises,
}

/// What a name of a Python module is once all of it ran.
#[derive(Clone, PartialEq)]
enum Ends {
    Absent,
    Gives,
    /// Another value, by the text that sets it.
    Set(String),
    Gone,
    Unknown,
    /// This way ends in an error or is not for importers.
    Never,
}

impl Flow {
    fn after(&self, was: Ends) -> Ends {
        match (self, was) {
            (_, Ends::Never) | (Flow::Raises, _) => Ends::Never,
            (Flow::Gives, _) => Ends::Gives,
            (Flow::Set(t), _) => Ends::Set(t.clone()),
            (Flow::Gone, _) => Ends::Gone,
            (_, was @ (Ends::Gives | Ends::Set(_))) => was,
            _ => Ends::Unknown,
        }
    }
}

/// What several ways through a module leave of a name.
fn joined(ways: Vec<Ends>) -> Ends {
    let mut out: Vec<Ends> = Vec::new();
    for w in ways {
        if w != Ends::Never && !out.contains(&w) {
            out.push(w);
        }
    }
    if out.len() < 2 {
        return out.pop().unwrap_or(Ends::Never);
    }
    let mut texts: BTreeSet<&str> = BTreeSet::new();
    for w in &out {
        match w {
            Ends::Gives => texts.insert(""),
            Ends::Set(t) => texts.insert(t),
            _ => return Ends::Unknown,
        };
    }
    Ends::Set(texts.into_iter().collect::<Vec<_>>().join(" | "))
}

/// Whether an assignment gives a name the result of a call that gets the name itself: run = cache(1)(run).
fn handed_on(text: &str, name: &str) -> bool {
    if text.contains(":=") {
        return false;
    }
    let b = text.as_bytes();
    let (mut open, mut from) = (0i32, 0);
    for i in 0..b.len() {
        match b[i] {
            b'(' | b'[' | b'{' => open += 1,
            b')' | b']' | b'}' => open -= 1,
            b'=' if open == 0 => {
                // a comparison, or an operator that changes the value
                if b.get(i + 1) == Some(&b'=') || i > 0 && b"=!<>+-*/%&|^@".contains(&b[i - 1]) {
                    return false;
                }
                from = i + 1;
            }
            _ => {}
        }
    }
    let value = text[from..].trim();
    let Some(m) = skim_core::re!(r"^[A-Za-z_][\w.]*\s*\(").exec(value) else {
        return false;
    };
    let b = value.as_bytes();
    let (mut i, mut open, mut handed) = (byte(value, m.end()) - 1, 0i32, false);
    while i < b.len() {
        let c = b[i];
        if open == 0 && !matches!(c, b'(' | b'[' | b'.' | b' ') && !is_word(c) {
            return false;
        }
        // "f(run) if a else b" is no call
        if open == 0 && is_word(c) && !value[..i].trim_end().ends_with('.') {
            return false;
        }
        match c {
            b'(' | b'[' | b'{' => open += 1,
            b')' | b']' | b'}' => open -= 1,
            _ if is_word(c) => {
                let end = (i..b.len()).find(|k| !is_word(b[*k])).unwrap_or(b.len());
                let next = value[end..].trim_start();
                let taken = next.starts_with(['.', '(', '['])
                    || next.starts_with('=') && !next.starts_with("==");
                handed |= open > 0
                    && &value[i..end] == name
                    && !value[..i].trim_end().ends_with('.')
                    && !taken;
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    handed
}

/// The names of a file, by how its language gives them.
#[derive(Default)]
pub enum Names {
    /// A file that is not there, or of a language without a reader.
    #[default]
    Nothing,
    Script(Box<Exports>),
    Python(Box<Python>),
    Rust(Box<Rust>),
}

#[cfg(test)]
thread_local! {
    /// The files whose tables were built on this thread.
    pub static BUILT: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Names {
    pub fn new(file: &str, lines: &[String], lang: Option<&str>, known: &Imports) -> Names {
        #[cfg(test)]
        BUILT.with(|b| b.borrow_mut().push(file.to_string()));
        match lang {
            _ if is_typescript_family(lang) => {
                Names::Script(Box::new(Exports::new(file, &lines.join("\n"), known)))
            }
            Some("python") => Names::Python(Box::new(Python::new(lines, known))),
            Some("rust") => Names::Rust(Box::new(Rust::new(file, lines, known))),
            _ => Names::Nothing,
        }
    }

    pub fn reexports(&self) -> &[Reexport] {
        match self {
            Names::Nothing => &[],
            Names::Script(e) => &e.reexports,
            Names::Python(p) => &p.out,
            Names::Rust(r) => &r.out,
        }
    }

    pub fn script(&self) -> Option<&Exports> {
        match self {
            Names::Script(e) => Some(e),
            _ => None,
        }
    }
}

/// What a statement of a Python file does with a name.
#[derive(Debug, PartialEq)]
pub enum Act {
    /// It is the function or class of this name; the line it stands on.
    Own(i64),
    /// It imports the name: the symbol, when the index has one.
    Import(Option<String>),
    Deletes,
    /// It binds the name to something else.
    Other,
}

#[derive(Default)]
pub struct Python {
    out: Vec<Reexport>,
    /// By name: what the statements do with it, in order; whether they always run.
    acts: BTreeMap<String, Vec<(usize, Act, bool)>>,
    /// "from x import *": place in the order, file when the index knows it, whether it always runs.
    stars: Vec<(usize, Option<String>, bool)>,
    /// Names that functions of the file declare global.
    globals: HashSet<String>,
    /// It may give names its statements do not show.
    dynamic: bool,
    pub all: Listed,
    /// By name: the statements that touch it.
    flows: HashMap<String, Vec<(usize, Flow)>>,
    raises: Vec<usize>,
    /// By statement: the branches it stands in.
    at: Vec<Vec<(usize, usize)>>,
    chains: Vec<Vec<Arm>>,
}

/// One step on the way to what a Python name stands for.
pub enum Step<'a> {
    Act(&'a Act),
    Star(Option<&'a str>),
}

impl Python {
    fn new(lines: &[String], known: &Imports) -> Python {
        let src = Source::new(lines, Some("python"));
        let (stmts, globals, chains) = statements(&src);
        let mut out = Vec::new();
        for list in lists(&src, Some("python"), &stmts) {
            pieces(&src, Some("python"), known, None, list, &mut out);
        }
        let mut by_line: HashMap<i64, Vec<usize>> = HashMap::new();
        for (i, r) in out.iter().enumerate() {
            by_line.entry(r.line).or_default().push(i);
        }
        let mut table = Python {
            all: dunder_all(&src, &stmts),
            dynamic: ["globals", "exec", "modules", "setattr"]
                .iter()
                .any(|w| src.has(w)),
            globals,
            chains,
            at: stmts.iter().map(|s| s.at.clone()).collect(),
            ..Python::default()
        };
        for (n, s) in stmts.iter().enumerate() {
            let text = &src.mask[s.from..s.to];
            let b = binds(text);
            let here = || {
                (src.line(s.from)..=src.line(s.to))
                    .filter_map(|l| by_line.get(&l))
                    .flatten()
                    .map(|i| &out[*i])
            };
            if b.star {
                let of = here().find(|r| r.name == "*").map(|r| r.of.clone());
                table.stars.push((n, of, s.sure));
            }
            let import = skim_core::re!(r"^\s*(from|import)\b").test(text);
            if skim_core::re!(r"^\s*raise\b").test(text) {
                table.raises.push(n);
            }
            for name in &b.names {
                let flow = if b.own || import {
                    Flow::Gives
                } else if handed_on(text, name) {
                    Flow::Keeps
                } else {
                    Flow::Set(plain(&src.code[s.from..s.to]))
                };
                table.flows.entry(name.clone()).or_default().push((n, flow));
            }
            for name in &b.deletes {
                // "del run[0]" takes an item, not the name
                let bare = |c: char| c.is_whitespace() || c == '(' || c == ')';
                let rest = text.trim_start().trim_start_matches("del");
                if rest.split(',').any(|p| p.trim_matches(bare) == name) {
                    let flows = table.flows.entry(name.clone()).or_default();
                    flows.push((n, Flow::Gone));
                }
            }
            for name in b.names {
                let act = if b.own {
                    Act::Own(src.line(s.from))
                } else if import {
                    Act::Import(here().find(|r| r.name == name).map(|r| r.of.clone()))
                } else {
                    Act::Other
                };
                table.acts.entry(name).or_default().push((n, act, s.sure));
            }
            for name in b.deletes {
                let acts = table.acts.entry(name).or_default();
                acts.push((n, Act::Deletes, s.sure));
            }
        }
        table.out = out;
        table
    }

    /// What happens to a name, in the order of the file, and whether each step always runs.
    pub fn steps(&self, name: &str) -> Vec<(Step<'_>, bool)> {
        let acts = self.acts.get(name).into_iter().flatten();
        let mut out: Vec<(usize, Step, bool)> = acts
            .map(|(n, a, sure)| (*n, Step::Act(a), *sure))
            .chain(
                self.stars
                    .iter()
                    .map(|(n, of, sure)| (*n, Step::Star(of.as_deref()), *sure)),
            )
            .collect();
        out.sort_by_key(|x| x.0);
        out.into_iter().map(|(_, s, sure)| (s, sure)).collect()
    }

    /// What a name is once the whole module ran, by the statements the text shows.
    fn ends(&self, name: &str) -> Ends {
        let (star, raises) = (Flow::Star, Flow::Raises);
        let own = self.flows.get(name).into_iter().flatten();
        let mut items: Vec<(usize, &Flow)> = own.map(|(n, f)| (*n, f)).collect();
        items.extend(self.stars.iter().map(|s| (s.0, &star)));
        items.extend(self.raises.iter().map(|n| (*n, &raises)));
        items.sort_by_key(|x| x.0);
        match self.block(&items, 0, Ends::Absent, &mut Vec::new()) {
            Ends::Never => Ends::Unknown,
            out => out,
        }
    }

    /// Runs the statements of one block; seen gets what the name was after each of them.
    fn block(
        &self,
        items: &[(usize, &Flow)],
        depth: usize,
        mut state: Ends,
        seen: &mut Vec<Ends>,
    ) -> Ends {
        let mut i = 0;
        while i < items.len() {
            if let Some((chain, _)) = self.at[items[i].0].get(depth) {
                let same =
                    |x: &&(usize, &Flow)| self.at[x.0].get(depth).is_some_and(|b| b.0 == *chain);
                let n = items[i..].iter().take_while(same).count();
                state = self.chain(&self.chains[*chain], &items[i..i + n], depth, state, seen);
                i += n;
            } else {
                state = items[i].1.after(state);
                i += 1;
            }
            seen.push(state.clone());
        }
        state
    }

    /// Runs the arms of an if, try, loop, with or match.
    fn chain(
        &self,
        arms: &[Arm],
        items: &[(usize, &Flow)],
        depth: usize,
        state: Ends,
        seen: &mut Vec<Ends>,
    ) -> Ends {
        let arm = |k: usize, state: Ends, seen: &mut Vec<Ends>| {
            let own = items.iter().filter(|x| self.at[x.0][depth].1 == k);
            self.block(&own.copied().collect::<Vec<_>>(), depth + 1, state, seen)
        };
        let find = |word: &str| arms.iter().position(|a| a.word == word);
        match arms[0].word.as_str() {
            first @ ("if" | "case") => {
                let mut used: Vec<usize> = items.iter().map(|x| self.at[x.0][depth].1).collect();
                used.dedup();
                let main = arms[0].main;
                let idle = arms.len() - used.len() - usize::from(main && used.first() != Some(&0));
                let mut ways = Vec::new();
                for k in used.into_iter().filter(|k| *k > 0 || !main) {
                    ways.push(arm(k, state.clone(), seen));
                }
                let last = arms.last().is_some_and(|a| a.word == "else");
                if idle > 0 || first == "case" || !last {
                    ways.push(state);
                }
                joined(ways)
            }
            "try" => {
                let from = seen.len();
                seen.push(state.clone());
                let mut out = arm(0, state, seen);
                // an error may come after any statement of the body
                let start = joined(seen[from..].to_vec());
                if let Some(k) = find("else") {
                    out = arm(k, out, seen);
                }
                let mut ways = vec![out];
                for (k, _) in arms.iter().enumerate().filter(|(_, a)| a.word == "except") {
                    ways.push(arm(k, start.clone(), seen));
                }
                let out = joined(ways);
                match find("finally") {
                    Some(k) => arm(k, out, seen),
                    None => out,
                }
            }
            "match" => arm(0, state, seen),
            // a loop may not run, and "with" may swallow an error
            _ => {
                let body = arm(0, state.clone(), seen);
                let out = joined(vec![state, body]);
                match find("else") {
                    Some(k) => joined(vec![out.clone(), arm(k, out, seen)]),
                    None => out,
                }
            }
        }
    }

    /// Whether a name this module gave is lost in another state of it: Some(true) when that is proven, Some(false) when
    /// it is not known. Only what the statements do with the name counts; words such as globals() leave it open.
    pub fn loses(&self, now: &Python, name: &str) -> Option<bool> {
        let was = self.ends(name);
        match (&was, now.ends(name)) {
            (Ends::Gives | Ends::Set(_), Ends::Gives) => None,
            (Ends::Set(a), Ends::Set(b)) if *a == b => None,
            (Ends::Gives, Ends::Gone) => Some(!now.may_change(name) && !now.lazy()),
            (Ends::Gives | Ends::Set(_), _) => Some(false),
            // it may have been given, and is not for certain now
            (Ends::Unknown, Ends::Gone | Ends::Set(_)) => Some(false),
            _ => None,
        }
    }

    pub fn may_change(&self, name: &str) -> bool {
        self.dynamic || self.globals.contains(name)
    }

    /// Whether a module function gives the names nothing else gives.
    pub fn lazy(&self) -> bool {
        self.acts
            .get("__getattr__")
            .is_some_and(|a| a.iter().any(|x| matches!(x.1, Act::Own(_))))
    }

    pub fn binds(&self, name: &str) -> bool {
        self.acts
            .get(name)
            .is_some_and(|a| a.iter().any(|x| x.1 != Act::Deletes))
    }

    /// Names without a leading underscore; those that are only imported count where imports says so.
    pub fn public(&self, imports: bool) -> Vec<&String> {
        let counts = |a: &Act| match a {
            Act::Import(_) => imports,
            Act::Deletes => false,
            _ => true,
        };
        self.acts
            .iter()
            .filter(|(n, a)| !n.starts_with('_') && a.iter().any(|x| counts(&x.1)))
            .map(|(n, _)| n)
            .collect()
    }
}

/// Line and column, as the index counts them.
type Place = (i64, i64);

/// Where the module of a name stands: inside the file, or in one of its own, with the text of a #[path].
pub enum Child<'a> {
    Inside,
    File(Option<&'a str>),
}

/// How far a module is open: everywhere in the crate, below the module that holds it, below the parent of that one, or
/// as far as a path says that is not followed.
#[derive(Clone, Copy, PartialEq)]
pub enum Reach {
    All,
    Holder,
    Parent,
    Path,
}

/// What stands before "mod" says how far the module is open.
fn reach(before: &str) -> Reach {
    let Some(m) = skim_core::re!(r"\bpub\s*(?:\(([^)]*)\))?$").exec(before) else {
        return Reach::Holder;
    };
    let within = m.get(1).unwrap_or_default();
    let words: Vec<&str> = within.split_whitespace().collect();
    match words.strip_prefix(&["in"]).unwrap_or(&words) {
        [] | ["crate"] => Reach::All,
        ["self"] => Reach::Holder,
        ["super"] => Reach::Parent,
        _ => Reach::Path,
    }
}

/// The plain text of the path attribute between two offsets: #[path = "x"], or #[cfg_attr(condition, path = "x")] that
/// carries nothing else. The mask shows where it stands: the text of a string may look like one.
fn path_text(src: &Source, from: usize, to: usize) -> Option<String> {
    let seen = &src.mask[from..to];
    let m = skim_core::re!(r#"\bpath\s*=\s*(r#*)?""#).exec(seen)?;
    let begin = from + byte(seen, m.end());
    let end = begin + src.mask[begin..to].find('"')?;
    let text = &src.code[begin..end];
    let raw = m.get(1).filter(|r| !r.is_empty());
    if raw.is_none() && text.contains('\\') {
        return None;
    }
    let path = from + src.mask[from..begin].rfind("path")?;
    let depth = src.depth[path];
    let bytes = src.mask.as_bytes();
    let open = (from..path).rev().find(|i| src.depth[*i] < depth)?;
    let head = src.mask[from..open].trim_end();
    let own = &src.mask[open + 1..path];
    let marks = raw.map_or(0, |r| r.len() - 1);
    let tail = src.mask[end + 1..to].get(marks..)?.trim_start();
    let starts = |head: &str| head.trim_end().ends_with('#');
    let plain =
        bytes[open] == b'[' && starts(head) && own.trim().is_empty() && tail.starts_with(']');
    let on_condition = || {
        let attribute = head
            .strip_suffix("cfg_attr")?
            .trim_end()
            .strip_suffix('[')?;
        let parts = (open + 1..path).filter(|i| bytes[*i] == b',' && src.depth[*i] == depth);
        let tail = tail.strip_prefix(',').unwrap_or(tail).trim_start();
        let closed = tail.strip_prefix(')')?.trim_start().starts_with(']');
        let alone = parts.count() == 1 && own.trim_end().ends_with(',');
        (starts(attribute) && alone && closed).then_some(())
    };
    (plain || bytes[open] == b'(' && on_condition().is_some()).then(|| text.to_string())
}

/// "mod name { }".
struct Inline {
    name: String,
    /// How many brackets stand around it.
    depth: u16,
    from: Place,
    to: Place,
    /// Whether it is more than private.
    open: bool,
    reach: Reach,
    width: Width,
}

/// How far a module is open, from closed to pub; of what lies between, the path it names.
type Width = (u8, String);

/// A module a Rust file names: "mod a;" or "mod a { }".
pub struct Module {
    /// Its path inside the file: outer::inner.
    pub path: String,
    pub line: i64,
    /// The file holds it itself.
    pub inside: bool,
    width: Width,
}

impl Module {
    /// Whether it may be seen from fewer places than another one.
    pub fn narrower(&self, than: &Module) -> bool {
        self.width.0 < than.width.0 || self.width.0 == than.width.0 && self.width.1 != than.width.1
    }

    /// Whether all of the crate may name it, when the file is its root: pub, pub(crate), or pub(super) one level down.
    pub fn crate_wide(&self) -> bool {
        self.width.0 >= 2 || self.width.1 == "super" && self.path.matches("::").count() == 1
    }

    pub fn is_public(&self) -> bool {
        self.width.0 == 3
    }
}

/// What stands before "mod" as a width.
fn width(before: &str) -> Width {
    let Some(m) = skim_core::re!(r"\bpub\s*(?:\(([^)]*)\))?$").exec(before) else {
        return (0, String::new());
    };
    let within = m.get(1).unwrap_or_default();
    let words: Vec<&str> = within.split_whitespace().collect();
    match words.strip_prefix(&["in"]).unwrap_or(&words) {
        [] => (3, String::new()),
        ["crate"] => (2, String::new()),
        ["self"] => (0, String::new()),
        path => (1, path.concat()),
    }
}

#[derive(Default)]
pub struct Rust {
    out: Vec<Reexport>,
    /// Names that a use brings in without passing them on.
    uses: HashSet<String>,
    /// The conditions (#[cfg], #[cfg_attr]) of items: from where to where each holds.
    conditions: Vec<(Place, Place, String)>,
    /// "mod name;": line, name and place, and how far it is open.
    mods: Vec<(i64, String, Place, Width)>,
    /// The modules the file holds itself.
    inline: Vec<Inline>,
    /// Where modules stand whose files a #[path] names, with its text when that is plain and at the top level.
    pathed: HashMap<Place, Option<String>>,
    /// Where the text ends: only what holds for the whole file holds there.
    end: Place,
}

impl Rust {
    fn new(file: &str, lines: &[String], known: &Imports) -> Rust {
        let src = Source::new(lines, Some("rust"));
        let mut table = Rust {
            end: src.place(src.mask.len()),
            ..Rust::default()
        };
        for at in src.words("mod") {
            let before = &src.mask[..at];
            let own = before.rfind([';', '{', '}']).map_or(0, |i| i + 1);
            if skim_core::re!(r"\bpath\s*=").test(&before[own..]) {
                // a second one leaves open which counts
                let more = skim_core::re!(r"\bpath\s*=[\s\S]*\bpath\s*=").test(&before[own..]);
                let file = path_text(&src, own, at).filter(|_| src.depth[at] == 0 && !more);
                table.pathed.insert(src.place(at), file);
            }
            let rest = &src.mask[at + "mod".len()..];
            if let Some(m) = skim_core::re!(r"^\s+(?:r#)?(\w+)\s*;")
                .exec(&rest[..rest.find([';', '{']).map_or(0, |i| i + 1)])
            {
                let place = src.place(at);
                let width = width(before[own..].trim_end());
                table
                    .mods
                    .push((place.0, m.get(1).unwrap_or_default(), place, width));
            } else if let Some(open) = rest
                .find([';', '{'])
                .filter(|i| rest[*i..].starts_with('{'))
                && let Some(m) = skim_core::re!(r"^\s+(?:r#)?(\w+)\s*$").exec(&rest[..open])
            {
                let to = src.closing(at + "mod".len() + open);
                let before = before[own..].trim_end();
                let reach = reach(before);
                table.inline.push(Inline {
                    name: m.get(1).unwrap_or_default(),
                    depth: src.depth[at],
                    from: src.place(at),
                    to: src.place(src.floor(to)),
                    open: reach != Reach::Holder,
                    reach,
                    width: width(before),
                });
            }
        }
        let paths = module_paths(known);
        // by statement: how many names stood before it, and its place
        let mut passes: Vec<(usize, Place)> = Vec::new();
        for list in lists(&src, Some("rust"), &[]) {
            passes.push((table.out.len(), src.place(list.0)));
            let own = Own {
                paths: &paths,
                file,
                inline: &table.inline,
            };
            pieces(&src, Some("rust"), known, Some(&own), list, &mut table.out);
        }
        for at in src.words("use") {
            let end = src.mask[at..].find(';').map_or(at, |i| at + i);
            if !src.mask[..at].trim_end().ends_with(['b', ')']) {
                let words = src.mask[at..end].split(|c: char| !(c.is_alphanumeric() || c == '_'));
                table.uses.extend(words.map(str::to_string));
            }
        }
        for (at, _) in src.mask.match_indices('#') {
            let inner = src.mask[at + 1..].starts_with('!');
            let open = at + 1 + usize::from(inner);
            if !src.mask[open..].starts_with('[') {
                continue;
            }
            let end = src.closing(open);
            let text: String = src.code[open + 1..end].split_whitespace().collect();
            if !skim_core::re!(r"^cfg(_attr)?\(").test(&text) {
                continue;
            }
            let base = src.depth[at];
            let to = if inner {
                // to the end of what it stands in
                (end..src.mask.len()).find(|i| src.depth[*i] < base)
            } else {
                (end + 1..src.mask.len())
                    .find(|i| {
                        src.depth[*i] < base
                            || src.depth[*i] == base
                                && (src.mask.as_bytes()[*i] == b';'
                                    || src.mask.as_bytes()[*i] == b'{')
                    })
                    .map(|i| {
                        if src.mask.as_bytes()[i] == b'{' {
                            src.closing(i)
                        } else {
                            i
                        }
                    })
            };
            let from = if inner && base == 0 { 0 } else { at };
            let to = src.floor(to.unwrap_or(src.mask.len()));
            table
                .conditions
                .push((src.place(from), src.place(to), text));
        }
        for (i, (from, at)) in passes.iter().enumerate() {
            let to = passes.get(i + 1).map_or(table.out.len(), |p| p.0);
            // #[cfg_attr] counts where it carries a condition, not a note for the documentation
            let mut holds = table.conditions(*at);
            holds.retain(|c| skim_core::re!(r"^cfg\(|^cfg_attr\(.*,cfg\(").test(c));
            for r in &mut table.out[*from..to] {
                r.conditions = holds.clone();
            }
        }
        table
    }

    /// The modules the file names, in its order.
    pub fn modules(&self) -> Vec<Module> {
        let files = self.mods.iter().map(|m| (m.2, None, &m.1, &m.3));
        let inside = self
            .inline
            .iter()
            .map(|m| (m.from, Some(m.to), &m.name, &m.width));
        let mut all: Vec<_> = files.chain(inside).collect();
        all.sort_by_key(|m| m.0);
        let mut around: Vec<(Place, String)> = Vec::new();
        let mut out = Vec::new();
        for (from, to, name, width) in all {
            around.retain(|(end, _)| from <= *end);
            let path = match around.last() {
                Some((_, outer)) => format!("{outer}::{name}"),
                None => name.clone(),
            };
            if let Some(to) = to {
                around.push((to, path.clone()));
            }
            out.push(Module {
                path,
                line: from.0,
                inside: to.is_some(),
                width: width.clone(),
            });
        }
        out
    }

    pub fn uses(&self, name: &str) -> bool {
        self.uses.contains(name)
    }

    /// The conditions that hold at a place of the file.
    pub fn conditions(&self, at: Place) -> BTreeSet<String> {
        self.conditions
            .iter()
            .filter(|(from, to, _)| *from <= at && at <= *to)
            .map(|(_, _, text)| text.clone())
            .collect()
    }

    /// The modules of the file around a place, from the outside in.
    fn around(&self, at: Place) -> Vec<&Inline> {
        let mut out: Vec<&Inline> = self.inline.iter().collect();
        out.retain(|m| m.from <= at && at <= m.to);
        out.sort_by_key(|m| m.depth);
        out
    }

    /// The module of the file a place stands in (a::b), empty at its top level; and whether it is visible outside.
    pub fn module_of(&self, at: Place) -> (String, bool) {
        let around = self.around(at);
        let names: Vec<&str> = around.iter().map(|m| m.name.as_str()).collect();
        (names.join("::"), around.iter().all(|m| m.open))
    }

    /// Whether modules in other files may name what stands at a place: a private module is open to all that stands below
    /// the module that holds it.
    pub fn seen_below(&self, at: Place) -> bool {
        let around = self.around(at);
        let Some(private) = around.iter().rposition(|m| !m.open) else {
            return true;
        };
        let holder = private.checked_sub(1).map(|i| around[i]);
        self.mods
            .iter()
            .any(|(_, _, p, _)| holder.is_none_or(|h| h.from <= *p && *p <= h.to))
    }

    /// The modules on the way to one the file holds that are not open to the whole crate: what holds each, and how far it
    /// is open.
    pub fn limits(&self, module: &str) -> Vec<(String, Reach)> {
        let mut all = self.inline.iter().map(|m| m.from);
        let Some(at) = all.find(|at| self.module_of(*at).0 == module) else {
            return vec![];
        };
        let around = self.around(at);
        let holder = |i: usize| {
            let names: Vec<&str> = around[..i].iter().map(|m| m.name.as_str()).collect();
            names.join("::")
        };
        let limited = around
            .iter()
            .enumerate()
            .filter(|(_, m)| m.reach != Reach::All);
        limited.map(|(i, m)| (holder(i), m.reach)).collect()
    }

    /// The module of the file in which "mod name;" stands on a line, empty at its top level.
    pub fn mod_in(&self, line: i64, name: &str) -> Option<String> {
        let (_, _, place, _) = self
            .mods
            .iter()
            .find(|(l, n, ..)| *l == line && n == name)?;
        Some(self.module_of(*place).0)
    }

    /// Where the module of a name directly in a module of the file stands; None when no text shows it, when there are
    /// two, or when a #[path] that is not plain names its file.
    pub fn child(&self, module: &str, name: &str) -> Option<Child<'_>> {
        let files = self
            .mods
            .iter()
            .filter(|m| m.1 == name)
            .map(|m| (m.2, true));
        let files = files.filter(|(at, _)| self.module_of(*at).0 == module);
        let path = if module.is_empty() {
            name.to_string()
        } else {
            format!("{module}::{name}")
        };
        let inline = self.inline.iter().map(|m| (m.from, false));
        let inline = inline.filter(|(at, _)| self.module_of(*at).0 == path);
        let mut all = files.chain(inline);
        let (at, own) = all.next()?;
        if all.next().is_some() {
            return None;
        }
        match self.pathed.get(&at) {
            _ if !own => Some(Child::Inside),
            None => Some(Child::File(None)),
            Some(path) => path.as_deref().map(|p| Child::File(Some(p))),
        }
    }

    /// Whether the file holds one module of this path, and nothing else that may be it.
    pub fn holds(&self, module: &str) -> bool {
        let all = self.inline.iter();
        all.filter(|m| self.module_of(m.from).0 == module).count() == 1
    }

    /// Whether the file names a module so in any way.
    pub fn may_hold(&self, name: &str) -> bool {
        self.inline.iter().any(|m| m.name == name) || self.mods.iter().any(|m| m.1 == name)
    }

    /// Whether a statement on the lines of a module the file holds may pass a name on.
    pub fn passes_in(&self, module: &str, name: &str) -> bool {
        let mut modules = self.inline.iter();
        modules.any(|m| {
            let mut inside = self
                .out
                .iter()
                .filter(|r| m.from.0 <= r.line && r.line <= m.to.0);
            self.module_of(m.from).0 == module && inside.any(|r| r.name == name || r.name == "*")
        })
    }

    /// Whether a module the file holds passes names on.
    pub fn passes_on(&self, module: &str) -> bool {
        self.inline.iter().any(|m| {
            let mut lines = self.out.iter().map(|r| r.line);
            self.module_of(m.from).0 == module && lines.any(|l| m.from.0 <= l && l <= m.to.0)
        })
    }

    /// The conditions of the whole file.
    pub fn whole(&self) -> BTreeSet<String> {
        self.conditions(self.end)
    }

    /// The conditions of "mod name;" on a line; None when it does not stand there.
    pub fn module(&self, line: i64, name: &str) -> Option<BTreeSet<String>> {
        let (_, _, place, _) = self
            .mods
            .iter()
            .find(|(l, n, ..)| *l == line && n == name)?;
        Some(self.conditions(*place))
    }
}

/// A statement that passes names on: where they begin and end, whether for the crate only, and whether it always holds.
type List = (usize, usize, bool, bool);

/// The statements that pass names on.
fn lists(src: &Source, lang: Option<&str>, stmts: &[Stmt]) -> Vec<List> {
    let mask = src.mask.as_str();
    let mut out = Vec::new();
    if lang == Some("python") {
        for s in stmts {
            let text = &mask[s.from..s.to];
            if let Some(m) = skim_core::re!(r"^\s*from\s*[\w.]+\s*import\b").exec(text) {
                out.push((s.from + byte(text, m.end()), s.to, false, s.sure));
            }
        }
        return out;
    }
    let whole = !mask.contains("#![cfg");
    for at in src.words("use") {
        let before = mask[..at].trim_end();
        let start = before.rfind([';', '{', '}']).map_or(0, |i| i + 1);
        let head = &before[start..];
        let Some(m) = skim_core::re!(r"\bpub\s*(\([^)]*\))?$").exec(head) else {
            continue;
        };
        let end = mask[at..].find(';').map_or(mask.len(), |i| at + i);
        let sure = src.depth[at] == 0 && !head.contains("cfg") && whole;
        out.push((at + 3, end, m.get(1).is_some(), sure));
    }
    out
}

/// Modules by the line of the statement and the path that names them.
type Paths = HashMap<(i64, Vec<String>), String>;

/// The paths of the modules a Rust file imports. The index keeps the path of one name of each file a statement takes
/// from: what of it names the file is told by the name of the file.
fn module_paths(known: &Imports) -> Paths {
    let mut out = Paths::new();
    for ((line, spec), id) in &known.specs {
        let file = id.split('#').next().unwrap_or_default();
        let outside = file
            .strip_prefix("ext:")
            .or(file.strip_prefix("unresolved:"));
        let steps: Vec<String> = outside
            .unwrap_or(spec)
            .split("::")
            .map(|s| s.trim().to_string())
            .collect();
        if outside.is_some() {
            out.insert((*line, steps), id.clone());
            continue;
        }
        let stem = file.strip_suffix("/mod.rs").or(file.strip_suffix(".rs"));
        let stem = format!("/{}", stem.unwrap_or(file));
        let lead = steps
            .iter()
            .take_while(|s| matches!(s.as_str(), "crate" | "self" | "super"))
            .count();
        let named = (lead + 1..=steps.len())
            .rev()
            .find(|k| stem.ends_with(&format!("/{}", steps[lead..*k].join("/"))));
        let root = matches!(
            file.rsplit('/').next(),
            Some("lib.rs" | "main.rs" | "mod.rs")
        );
        if let Some(k) = named.or((root && lead > 0).then_some(lead)) {
            out.insert((*line, steps[..k].to_vec()), id.clone());
        }
    }
    out
}

/// What tells the module a path of a Rust file names.
struct Own<'a> {
    paths: &'a Paths,
    file: &'a str,
    inline: &'a [Inline],
}

/// The module of the file itself that a path at its top level leads to: self::a::b.
fn own_inline(own: &Own, path: &[String]) -> Option<String> {
    let path = path.strip_prefix(&["self".to_string()]).unwrap_or(path);
    let first = path.first()?;
    let known = own.inline.iter().any(|m| m.depth == 0 && m.name == *first);
    known.then(|| path.join("::"))
}

/// The module a path leads to, and what the path names inside its file. One the index does not show is no module of
/// the project: what it gives is not known.
fn own_module(paths: &Paths, line: i64, path: &[String]) -> (String, Option<String>) {
    for k in (1..=path.len()).rev() {
        if let Some(id) = paths.get(&(line, path[..k].to_vec())) {
            let outside = id.starts_with("ext:") || id.starts_with("unresolved:");
            let rest = &path[k..];
            let item = (!outside && !rest.is_empty()).then(|| rest.join("::"));
            return (id.clone(), item);
        }
    }
    (format!("unresolved:{}", path.join("::")), None)
}

/// The names of one statement.
fn pieces(
    src: &Source,
    lang: Option<&str>,
    known: &Imports,
    paths: Option<&Own>,
    (from, to, inner, sure): List,
    out: &mut Vec<Reexport>,
) {
    let modules: Vec<&String> = (src.line(from)..=src.line(to))
        .filter_map(|l| known.modules.get(&l))
        .flatten()
        .collect();
    let mut at = from;
    // what stands before each open bracket: use a::{b, c::{d}}
    let mut around: Vec<Vec<String>> = Vec::new();
    for piece in src.mask[from..to].split([',', '{', '}', '(', ')', ';']) {
        let begin = at;
        at += piece.len() + 1;
        let mut own: Vec<String> = Vec::new();
        if paths.is_some() {
            own = around.last().cloned().unwrap_or_default();
            let words = piece.split_whitespace().take_while(|w| *w != "as");
            let text: String = words.collect();
            let steps = text.split("::").filter(|s| !s.is_empty() && *s != "*");
            own.extend(steps.map(str::to_string));
            match src.mask.as_bytes()[..to].get(at - 1) {
                Some(b'{') => around.push(own.clone()),
                Some(b'}') => {
                    around.pop();
                }
                _ => {}
            }
        }
        let path = piece.rfind("::").map_or(0, |i| i + 2);
        let leaf = &piece[path..];
        let mut words = leaf.split_whitespace().filter(|w| *w != "\\");
        let Some(name) = words.next() else {
            continue;
        };
        let alias = words
            .next()
            .filter(|w| *w == "as")
            .and_then(|_| words.next());
        if name == "self" && alias.is_none() || alias == Some("_") {
            continue;
        }
        let offset = begin + path + (name.as_ptr() as usize - leaf.as_ptr() as usize);
        let (line, col) = src.place(offset);
        let symbol = known.symbols.get(&(line, col));
        let whole = name == "*" && alias.is_none();
        // a statement the index does not know may be text of another kind
        if symbol.is_none() && modules.is_empty() {
            continue;
        }
        // of what is not in the index a Python file passes on nothing we can tell from its own use
        if lang == Some("python") && symbol.is_none() && !whole {
            continue;
        }
        // in Rust the path of the name says which of the modules is its own
        let (module, item) = match paths {
            Some(p) if symbol.is_none() => {
                let module = &own[..own.len() - usize::from(!whole && !own.is_empty())];
                match own_inline(p, module).filter(|_| src.depth[from] == 0) {
                    Some(item) => (format!("{}#{MODULE_NAME}", p.file), Some(item)),
                    None => {
                        let (module, item) = own_module(p.paths, src.line(from), &own);
                        // of a name the last step is the name itself
                        let item = if whole {
                            item
                        } else {
                            item.and_then(|i| i.rsplit_once("::").map(|(i, _)| i.to_string()))
                        };
                        (module, item)
                    }
                }
            }
            _ => (
                modules.first().map_or(String::new(), |m| m.to_string()),
                None,
            ),
        };
        out.push(Reexport {
            name: alias.unwrap_or(name).to_string(),
            of: match symbol {
                Some(id) => id.clone(),
                None if whole => module,
                None => match &item {
                    Some(item) => format!("{item}::{name} of {module}"),
                    None => format!("{name} of {module}"),
                },
            },
            item,
            line,
            type_only: false,
            inner,
            sure,
            via: None,
            conditions: BTreeSet::new(),
        });
    }
}

/// The statements of a Python file outside its functions and classes, and the names those declare global.
fn statements(src: &Source) -> (Vec<Stmt>, HashSet<String>, Vec<Vec<Arm>>) {
    let mask = src.mask.as_str();
    let mut out = Vec::new();
    let mut globals = HashSet::new();
    let mut chains: Vec<Vec<Arm>> = Vec::new();
    // indent of each open block, whether it is a function or class, and which branch it is
    let mut blocks: Vec<(usize, bool, Option<(usize, usize)>)> = Vec::new();
    let mut line = 0;
    while line < src.starts.len() {
        let from = src.starts[line];
        let mut end = src.eol(from);
        while end < mask.len()
            && (src.depth[end] > src.depth[from] || mask[from..end].ends_with('\\'))
        {
            end = src.eol(end + 1);
        }
        line = src.line(end) as usize;
        let text = &mask[from..end];
        let body = text.trim_start();
        if body.is_empty() {
            continue;
        }
        let indent = text.len() - body.len();
        // the branch that ends right before this line
        let mut ended = None;
        while let Some(b) = blocks.pop_if(|b| b.0 >= indent) {
            ended = b.2.filter(|_| b.0 == indent);
        }
        let inside = blocks.iter().any(|b| b.1);
        let own = skim_core::re!(r"^(async\s+)?(def|class)\b").test(body);
        let compound = own
            || skim_core::re!(
                r"^(async\s+)?(if|elif|else|try|except|finally|for|while|with|match|case)\b"
            )
            .test(body);
        if inside && let Some(names) = body.strip_prefix("global ") {
            globals.extend(names.split(',').map(|n| n.trim().to_string()));
        }
        let start = from + indent;
        let base = src.depth[start];
        // the colon that opens the block
        let colon = compound
            .then(|| (start..end).find(|i| mask.as_bytes()[*i] == b':' && src.depth[*i] == base))
            .flatten();
        let arm = colon.filter(|_| !own).map(|c| {
            let word = skim_core::re!(r"^(?:async\s+)?(\w+)").exec(body);
            let word = word.and_then(|m| m.get(1)).unwrap_or_default();
            let goes_on = |chain: usize| match word.as_str() {
                "elif" | "else" | "except" | "finally" => true,
                "case" => chains[chain][0].word == "case",
                _ => false,
            };
            let chain = match ended.filter(|e: &(usize, usize)| goes_on(e.0)) {
                Some((chain, _)) => chain,
                None => {
                    chains.push(Vec::new());
                    chains.len() - 1
                }
            };
            let main = skim_core::re!(r#"^if\s+\(?\s*__name__\s*==\s*["']__main__["']\s*\)?\s*$"#)
                .test(&src.code[start..c]);
            chains[chain].push(Arm { word, main });
            (chain, chains[chain].len() - 1)
        });
        if !inside {
            let around = blocks.iter().filter_map(|b| b.2).chain(arm);
            let around: Vec<(usize, usize)> = around.collect();
            let head = if own { None } else { colon };
            let mut parts = vec![(start, head.unwrap_or(end), indent == 0)];
            if let Some(c) = head {
                parts.push((c + 1, end, false));
            }
            for (a, b, sure) in parts {
                let mut at = a;
                for i in (a..b).chain([b]) {
                    if i == b || !own && mask.as_bytes()[i] == b';' && src.depth[i] == base {
                        if !mask[at..i].trim().is_empty() {
                            out.push(Stmt {
                                from: at,
                                to: i,
                                sure,
                                at: around.clone(),
                            });
                        }
                        at = i + 1;
                    }
                }
            }
        }
        if colon.is_some() {
            blocks.push((indent, own, arm));
        }
    }
    (out, globals, chains)
}

/// What a Python statement does with names.
#[derive(Debug, Default, PartialEq)]
struct Binds {
    names: Vec<String>,
    /// It is the function or class of this name.
    own: bool,
    deletes: Vec<String>,
    star: bool,
}

fn binds(text: &str) -> Binds {
    let t = text.trim().trim_end_matches(':');
    let mut out = Binds::default();
    let words = |t: &str| -> Vec<String> {
        t.split([',', '(', ')', '[', ']', '*'])
            .map(str::trim)
            .filter(|w| !w.is_empty() && w.bytes().all(is_word))
            .map(str::to_string)
            .collect()
    };
    if let Some(m) = skim_core::re!(r"^(async\s+)?(def|class)\s+(\w+)").exec(t) {
        out.names.extend(m.get(3));
        out.own = true;
        return out;
    }
    if let Some(m) = skim_core::re!(r"^(from\s*[\w.]+\s*)?import\b").exec(t) {
        let from = m.get(1).is_some();
        for piece in t[byte(t, m.end())..].split([',', '(', ')']) {
            let w: Vec<&str> = piece.split_whitespace().filter(|w| *w != "\\").collect();
            match w[..] {
                ["*"] => out.star = true,
                [_, "as", n] => out.names.push(n.into()),
                [n] if from => out.names.push(n.into()),
                [n] => out.names.extend(n.split('.').next().map(str::to_string)),
                _ => {}
            }
        }
        return out;
    }
    if let Some(rest) = t.strip_prefix("del ") {
        out.deletes = words(rest);
        return out;
    }
    if let Some(m) = skim_core::re!(r"^(async\s+)?for\b(.*?)\bin\b").exec(t) {
        out.names.extend(words(&m.get(2).unwrap_or_default()));
    }
    if skim_core::re!(r"^(async\s+)?(with|except)\b").test(t) {
        let parts: Vec<&str> = t.split(" as ").collect();
        for p in &parts[1..] {
            let end = p.find([',', ')', ':']).unwrap_or(p.len());
            out.names.extend(words(&p[..end]));
        }
    }
    if let Some(m) = skim_core::re!(r"^(\w+)\s*(\+|-|\*|/|%|&|\||\^|@|<<|>>)+=").exec(t) {
        out.names.extend(m.get(1));
    }
    for (i, _) in t.match_indices(":=") {
        let before = t[..i].trim_end();
        let from = before
            .bytes()
            .rposition(|b| !is_word(b))
            .map_or(0, |n| n + 1);
        out.names.push(before[from..].into());
    }
    // targets of an assignment: what stands before each "=" outside brackets
    let b = t.as_bytes();
    let (mut open, mut from) = (0i32, 0);
    for i in 0..b.len() {
        match b[i] {
            b'(' | b'[' | b'{' => open += 1,
            b')' | b']' | b'}' => open -= 1,
            b'=' if open == 0
                && b.get(i + 1) != Some(&b'=')
                && (i == 0 || !b"=!<>:+-*/%&|^@".contains(&b[i - 1])) =>
            {
                let target = t[from..i].split(':').next().unwrap_or_default();
                // an item of a value is set, not its name
                let target = &skim_core::re!(r"[\w.]+\s*\[[^\]]*\]").replace_all(target, "");
                out.names.extend(words(target));
                from = i + 1;
            }
            _ => {}
        }
    }
    out
}

fn plain(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A list of public names as a file writes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    /// The names with their lines.
    pub names: BTreeMap<String, i64>,
    /// Parts that hold names no text shows. Of CommonJS without the mark of TypeScript also, after an empty
    /// one, the text of what stands on a condition or in a function, in its order: a change there is not judged.
    pub others: Vec<String>,
    /// CommonJS: others without those texts.
    pub unread: Vec<String>,
    /// Whether others holds such texts.
    pub by_text: bool,
    /// What the "return" statements of a function give that makes the object, when they are several or stand on a
    /// condition. A change is not judged, and says nothing about a name that is lost without it.
    pub returns: Vec<String>,
    /// Names set on a condition, with the number of places that give them a value: "= void 0" is none.
    pub perhaps: BTreeMap<String, usize>,
    /// Names that are only set to void 0 or undefined: that gives nothing.
    pub blank: BTreeSet<String>,
    /// Names that may be set to void 0 after they had a value, with the number of places: on a condition below the
    /// value, and in bodies of functions, wherever they stand.
    pub taken_back: BTreeMap<String, (usize, usize)>,
    /// What the parts that are not read may give.
    pub gives: BTreeSet<Gives>,
    /// Names set to void 0 whatever happens, after a part that is not read may have given them.
    pub emptied: BTreeSet<String>,
    pub any: bool,
}

/// What a part that is not read may give.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Gives {
    Nothing,
    Name(String),
    Any,
}

impl Listed {
    /// Whether a part that is not read may give a name.
    pub fn may_give(&self, name: &str) -> bool {
        self.gives.iter().any(|g| match g {
            Gives::Nothing => false,
            Gives::Name(n) => n == name,
            Gives::Any => true,
        })
    }

    /// Names that may be lost: fewer places give them a value on a condition, they have one only on a condition
    /// now, or more places may take it back.
    pub fn doubtful<'a>(&'a self, now: &'a Listed) -> Vec<&'a str> {
        let mut out: BTreeSet<&str> = BTreeSet::new();
        for (name, was) in &self.perhaps {
            if self.names.contains_key(name) || now.names.contains_key(name) {
                continue;
            }
            let blank = now.blank.contains(name).then_some(0);
            let is = now.perhaps.get(name).copied().or(blank);
            if is.is_none_or(|is| is < *was) {
                out.insert(name);
            }
        }
        for name in self.names.keys() {
            if !now.names.contains_key(name) && now.perhaps.contains_key(name) {
                out.insert(name);
            }
        }
        for (name, is) in &now.taken_back {
            let was = self.taken_back.get(name).copied().unwrap_or_default();
            // one of a kind does not stand for one of the other
            let more = is.0 > was.0 || is.1 > was.1;
            let on_condition = self.perhaps.get(name).is_some_and(|places| *places > 0);
            if more && (self.names.contains_key(name) || on_condition || self.may_give(name)) {
                out.insert(name);
            }
        }
        // a name the text shows at base is told as gone
        for name in now.emptied.difference(&self.emptied) {
            if !self.names.contains_key(name) && self.may_give(name) {
                out.insert(name);
            }
        }
        // where the texts differ, what is gone gets no row of its own: it is named with them
        if (self.by_text || now.by_text) && self.others != now.others {
            let gone = self
                .names
                .keys()
                .filter(|name| !now.names.contains_key(*name) && !now.perhaps.contains_key(*name));
            out.extend(gone.map(String::as_str));
        }
        out.into_iter().collect()
    }
}

/// The items of a bracket: offset and text without comments; end is the offset of its closing one.
fn items(src: &Source, open: usize) -> (Vec<(usize, &str)>, usize) {
    let inner = src.depth[open] + 1;
    let mut out = Vec::new();
    let mut at = open + 1;
    let mask = src.mask.as_bytes();
    for i in open + 1..mask.len() {
        let closes = matches!(mask[i], b')' | b']' | b'}') && src.depth[i] == inner;
        if closes || mask[i] == b',' && src.depth[i] == inner {
            let text = &src.code[at..i];
            let lead = text.len() - text.trim_start().len();
            if !text.trim().is_empty() {
                out.push((at + lead, text.trim()));
            }
            at = i + 1;
        }
        if closes {
            return (out, i);
        }
    }
    (out, mask.len())
}

/// The text of a plain string literal.
fn literal(t: &str) -> Option<&str> {
    let q = t.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let inner = t.strip_prefix(q)?.strip_suffix(q)?;
    (!inner.contains(['"', '\'', '\\', '\n'])).then_some(inner)
}

/// The names of __all__.
fn dunder_all(src: &Source, stmts: &[Stmt]) -> Listed {
    let mut out = Listed::default();
    for s in stmts {
        let text = &src.mask[s.from..s.to];
        if !text.contains("__all__") || skim_core::re!(r"^\s*(from|import|def|class)\b").test(text)
        {
            continue;
        }
        let form = skim_core::re!(
            r"^\s*__all__\s*(?:(?::[^=]*)?(=|\+=)\s*|\.\s*(extend|append)\s*\(\s*)(?=[\[(\x22\x27])"
        )
        .exec(text);
        let read = form.as_ref().and_then(|m| {
            let at = s.from + byte(text, m.end());
            let rest = src.code[at..s.to].trim_end();
            if m.get(2).as_deref() == Some("append") {
                let name = literal(rest.strip_suffix(')')?.trim_end())?;
                return Some(vec![(at, name)]);
            }
            let (found, end) = if rest.starts_with(['[', '(']) {
                items(src, at)
            } else {
                // a tuple without brackets
                let mut from = at;
                let mut v = Vec::new();
                for p in rest.split(',') {
                    let lead = p.len() - p.trim_start().len();
                    if !p.trim().is_empty() {
                        v.push((from + lead, p.trim()));
                    }
                    from += p.len() + 1;
                }
                (v, s.to.saturating_sub(1))
            };
            let after = src.code[(end + 1).min(s.to)..s.to].trim();
            let closed = if m.get(2).is_some() { ")" } else { "" };
            if after != closed && !(m.get(2).is_some() && after == ",)") {
                return None;
            }
            found
                .into_iter()
                .map(|(i, t)| Some((i, literal(t)?)))
                .collect()
        });
        let sets = skim_core::re!(r"^\s*__all__\s*(:[^=]*)?=[^=]").test(text);
        if !sets && form.is_none() && skim_core::re!(r"^\s*__all__\s*:[^=]*$").test(text) {
            continue;
        }
        out.any = true;
        if sets && s.sure {
            out.names.clear();
            out.others.clear();
        }
        match read {
            Some(found) if s.sure => {
                for (i, name) in found {
                    out.names.entry(name.into()).or_insert(src.line(i));
                }
            }
            _ => out.others.push(plain(&src.code[s.from..s.to])),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str, lang: &str, symbols: &[(i64, i64)], modules: &[i64]) -> Names {
        let known = Imports {
            symbols: symbols.iter().map(|p| (*p, "x#y".into())).collect(),
            modules: modules.iter().map(|l| (*l, vec!["m".into()])).collect(),
            ..Imports::default()
        };
        let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        Names::new("a", &lines, Some(lang), &known)
    }

    fn python(text: &str) -> Python {
        match read(text, "python", &[], &[]) {
            Names::Python(p) => *p,
            _ => unreachable!(),
        }
    }

    fn rust(text: &str) -> Rust {
        match read(text, "rust", &[], &[]) {
            Names::Rust(r) => *r,
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_reexport_is_read_with_its_name_place_and_condition() {
        let names = |text: &str, lang: &str, symbols: &[(i64, i64)], modules: &[i64]| {
            read(text, lang, symbols, modules)
                .reexports()
                .iter()
                .map(|r| {
                    format!(
                        "{}{}{}@{}",
                        if r.sure { "" } else { "? " },
                        if r.inner { "inner " } else { "" },
                        r.name,
                        r.line
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(
                "pub use a::{b, c::d as e, self};\npub(crate) use a::f;\npub use a::*;\nuse a::g;\n#[cfg(x)]\npub use a::h;\nmod t {\n    pub use a::i;\n}",
                "rust",
                &[],
                &[1, 2, 3, 4, 6, 8]
            ),
            ["b@1", "e@1", "inner f@2", "*@3", "? h@6", "? i@8"]
        );
        assert_eq!(
            names(
                "from .a import (\n    m,\n    n as o,\n)\nfrom .a import *\nif x: from .a import p\ntry:\n    from .a import q\nexcept E:\n    pass\n\"\"\"\nfrom .a import r\n\"\"\"",
                "python",
                &[(2, 5), (3, 5), (6, 22), (8, 20), (12, 16)],
                &[1, 5, 6, 8, 12]
            ),
            ["m@2", "o@3", "*@5", "? p@6", "? q@8"]
        );
    }

    #[test]
    fn what_is_no_code_is_blanked_in_place() {
        for (lang, text, mask) in [
            (
                "rust",
                "f::<'a>('{', r#\"\"{\"#, '\\'')",
                "f::<'a>(' ', r#\"  \"#, '  ')",
            ),
            (
                "rust",
                "cr\"\\\" { br\"\\\" r\"\\\"",
                "cr\" \" { br\" \" r\" \"",
            ),
            ("rust", "c\"\\\"{\" b'{' r#if", "c\"   \" b' ' r#if"),
            ("rust", "/* /* { */ { */ x", "                x"),
            ("python", "a = '#{' # {", "a = '  '    "),
            ("python", "\"\"\"{\n'\"\"\" + x", "\"\"\" \n \"\"\" + x"),
            ("python", "é = 'é{'", "é = '   '"),
            ("python", "f\"a{b[\"(\"]}c\" (", "f\" {b[\" \"]} \" ("),
            ("python", "f\"{{(\" x", "f\"   \" x"),
            ("python", "f'{a:>{w}} ('", "f'{a: {w}}  '"),
            ("python", "f'{f\"{'('}\"}'", "f'{f\"{' '}\"}'"),
            ("python", "rf\"\\{x}(\"", "rf\" {x} \""),
            ("python", "f\"\\N{DASH}{x}\"", "f\"        {x}\""),
            ("python", "f\"{(\" x", "f\"  \" x"),
            ("python", "if\"{(\": x", "if\"  \": x"),
            (
                "python",
                "f\"\"\"{\n  a # }\n}(\"\"\"",
                "f\"\"\"{\n  a    \n} \"\"\"",
            ),
        ] {
            assert_eq!(blank(text, Some(lang)).1, mask, "{text}");
        }
        // as deep as one likes
        let deep = format!("{}x{}", "f'{".repeat(5000), "}'".repeat(5000));
        assert_eq!(blank(&deep, Some("python")).1.len(), deep.len());
    }

    #[test]
    fn a_python_statement_binds_its_names() {
        let of = |t: &str| binds(t).names.join(" ");
        for (t, want) in [
            ("m = 2", "m"),
            ("m: int = 2", "m"),
            ("m: int", ""),
            ("a = m = 2", "a m"),
            ("m, (n, *o) = f(k=1)", "m n o"),
            ("m += 1", "m"),
            ("m.x = 1", ""),
            ("m[0] = 1", ""),
            ("[m, n] = f()", "m n"),
            ("f(m, k=1)", ""),
            ("m == 2", ""),
            ("def m(a):", "m"),
            ("class m:", "m"),
            ("import m.n", "m"),
            ("import a as m", "m"),
            ("from x import (a, b as m)", "a m"),
            ("for m in x", "m"),
            ("with a as m, b as n", "m n"),
            ("if (m := 1)", "m"),
        ] {
            assert_eq!(of(t), want, "{t}");
        }
        assert_eq!(binds("del m, n").deletes, ["m", "n"]);
        assert!(binds("from x import *").star);
    }

    #[test]
    fn the_steps_of_a_python_name_keep_their_order() {
        let p = python("m = 1\nfrom x import *\nif y:\n    del m\ndef m(): pass\nimport n\n_o = 1");
        let steps: Vec<String> = p
            .steps("m")
            .iter()
            .map(|(s, sure)| match s {
                Step::Act(a) => format!("{a:?} {sure}"),
                Step::Star(of) => format!("star {of:?} {sure}"),
            })
            .collect();
        assert_eq!(
            steps,
            [
                "Other true",
                "star None true",
                "Deletes false",
                "Own(5) true"
            ]
        );
        assert_eq!(
            (p.binds("m"), p.binds("n"), p.binds("k")),
            (true, true, false)
        );
        assert_eq!((p.public(false).len(), p.public(true).len()), (1, 2));
        assert!(!p.lazy() && python("def __getattr__(n): pass").lazy());
        assert!(python("exec(x)").may_change("m") && !p.may_change("m"));
        assert!(python("def f():\n    global m\n    m = 1").may_change("m"));
    }

    #[test]
    fn a_list_of_names_is_read_or_kept_as_text() {
        for (t, names, others) in [
            ("__all__ = [\"a\", 'b',]", "a b", 0),
            ("__all__ = \"a\", \"b\"", "a b", 0),
            (
                "__all__ = []\n__all__.append(\"a\")\n__all__.extend((\"b\",))",
                "a b",
                0,
            ),
            ("__all__ = [\"a\"] + b", "", 1),
            ("__all__ = [\"a\" \"b\"]", "", 1),
            ("__all__ = [*b, \"a\"]", "", 1),
            ("__all__ = [\"a\"]\n__all__.remove(\"a\")", "a", 1),
            ("if x:\n    __all__ = [\"a\"]", "", 1),
            ("def f():\n    __all__ = [\"a\"]", "", 0),
            ("__all__ = f()\n__all__ = [\"a\"]", "a", 0),
        ] {
            let l = python(t).all;
            let got = l.names.into_keys().collect::<Vec<_>>().join(" ");
            assert_eq!((got.as_str(), l.others.len()), (names, others), "{t}");
        }
    }

    #[test]
    fn the_conditions_of_a_rust_item_are_those_around_it() {
        let r = rust(
            "#[cfg(unix)]\n#[inline]\npub fn a() {}\npub fn b() {}\n#[cfg( feature = \"x\" )] mod c; mod d;\n#[cfg(test)]\nmod e {\n    #![cfg(any())]\n    pub fn f(x: [u8; 2]) {}\n}\n// #[cfg(no)]\npub fn g() {}\n#[cfg_attr(z, inline)]\nstruct H;\nuse k::{l, m as n};",
        );
        let at = |line: i64, col: i64| {
            r.conditions((line, col))
                .into_iter()
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(at(3, 1), "cfg(unix)");
        assert_eq!(at(4, 1), "");
        assert_eq!(at(9, 5), "cfg(any()) cfg(test)");
        assert_eq!(at(12, 1), "");
        assert_eq!(at(14, 1), "cfg_attr(z,inline)");
        assert_eq!(r.module(5, "c").unwrap().len(), 1);
        assert_eq!(r.module(5, "d").unwrap().len(), 0);
        assert_eq!(r.module(5, "e"), None);
        assert!(r.uses("n") && !r.uses("a"));
        let whole = rust("#![cfg(unix)]\npub fn a() {}");
        assert_eq!(whole.conditions((2, 1)).len(), 1);
    }
}
