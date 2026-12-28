//! Structural pattern rules (src/rules/pattern.ts): semgrep/ast-grep style snippets with metavariables, matched on
//! a parser-neutral tree. $X binds one node, $$$X a sequence of sibling nodes, $_ and $$$ match without binding; inside
//! a string literal a metavariable matches any literal of the same kind and prefix. TS/JS parse with the compiler
//! (children as TypeScript 5 node.getChildren() has them), the other languages with tree-sitter.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tsrs_ast::{Kind, Node, SourceFile, SourceFileParseOptions};
use tsrs_core::{P, ScriptTarget, tspath};
use tsrs_scanner::{
    Scanner, get_ecma_line_and_utf16_character_of_position, get_token_pos_of_node, skip_trivia,
};

use super::cache::{CheckCache, PhaseFindings};
use super::pattern_pack::builtin_patterns;
use super::pattern_ts::{Child, fields};
use crate::config::{RulesConfig, where_regex};
use crate::index::{GRAMMAR_VERSION, TS_VERSION};
use crate::lang::catalog::{Catalog, compile_catalog};
use crate::lang::syntax::SyntaxProject;
use crate::lang::tree as tsx;
use crate::scan::redact;
use crate::slice::source::SourceView;
use crate::store::Store;
use crate::workspace::{Workspace, discover_files};
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{FindingFact, Location, finding_id, from_js};

fn is_ts_family(lang: &str) -> bool {
    lang == "typescript" || lang == "javascript"
}

fn is_syntax(lang: &str) -> bool {
    crate::lang::SYNTAX.contains(&lang)
}

fn collapse(s: &str) -> String {
    js::collapse_ws(s)
}

fn cut(s: &str, max: usize) -> String {
    if js::utf16_len(s) > max {
        format!("{}...", js::slice_utf16(s, 0, max - 3))
    } else {
        s.to_string()
    }
}

// --- parser-neutral trees ---------------------------------------------------------------------------------------

/// A string literal: family groups the node kinds one literal metavariable matches; prefix is f, r, b, ...
#[derive(Clone)]
struct Lit {
    family: String,
    prefix: String,
    content: Option<String>,
}

#[derive(Clone)]
struct G {
    kind: &'static str,
    /// Field of the parent the node fills: tree-sitter field name or TS property name.
    field: Option<&'static str>,
    /// False for anonymous tokens: punctuation, operators, keywords.
    named: bool,
    leaf: bool,
    start: usize,
    end: usize,
    line: i64,
    col: i64,
    end_line: i64,
    kids: Vec<usize>,
    parent: Option<usize>,
    lit: Option<Lit>,
    /// The compiler node (typed TS trees only); None for the tokens and lists getChildren synthesizes.
    ts: Option<P<Node>>,
    /// A TS string literal's value.
    cooked: Option<String>,
}

/// A parsed file: nodes in pre-order (0 is the root); offsets are UTF-8 bytes of src (TS) or UTF-16 units (tree-sitter).
pub struct Tree {
    nodes: Vec<G>,
    src: String,
    units: Option<Vec<u16>>,
}

impl Tree {
    fn slice(&self, start: usize, end: usize) -> String {
        match &self.units {
            Some(u) => String::from_utf16_lossy(&u[start..end]),
            None => self.src[start..end].to_string(),
        }
    }
    fn text(&self, i: usize) -> String {
        self.slice(self.nodes[i].start, self.nodes[i].end)
    }
    fn len_of(&self, s: &str) -> usize {
        if self.units.is_some() {
            js::utf16_len(s)
        } else {
            s.len()
        }
    }
    fn span_text(&self, nodes: &[usize]) -> String {
        match (nodes.first(), nodes.last()) {
            (Some(a), Some(b)) => self.slice(self.nodes[*a].start, self.nodes[*b].end),
            _ => String::new(),
        }
    }
}

struct B {
    g: G,
    kids: Vec<B>,
}

fn flatten(b: B, parent: Option<usize>, out: &mut Vec<G>) -> usize {
    let i = out.len();
    let mut g = b.g;
    g.parent = parent;
    out.push(g);
    let kids: Vec<usize> = b
        .kids
        .into_iter()
        .map(|k| flatten(k, Some(i), out))
        .collect();
    out[i].kids = kids;
    i
}

fn kind_name(k: Kind) -> &'static str {
    thread_local! {
        static NAMES: RefCell<HashMap<Kind, &'static str>> = RefCell::new(HashMap::new());
    }
    NAMES.with(|m| {
        *m.borrow_mut()
            .entry(k)
            .or_insert_with(|| Box::leak(format!("{k:?}").into_boxed_str()))
    })
}

// --- TypeScript compiler trees ----------------------------------------------------------------------------------

fn ts_dropped(k: Kind) -> bool {
    matches!(
        k,
        Kind::CommaToken
            | Kind::SemicolonToken
            | Kind::OpenParenToken
            | Kind::CloseParenToken
            | Kind::OpenBraceToken
            | Kind::CloseBraceToken
            | Kind::OpenBracketToken
            | Kind::CloseBracketToken
            | Kind::ColonToken
            | Kind::DotToken
            | Kind::EndOfFile
    ) || (Kind::JSDocTypeExpression..=Kind::JSDocImportTag).contains(&k)
}

const LIT_TS_STRING: &str = "ts-string";
const LIT_TS_TEMPLATE: &str = "ts-template";

fn lit_kinds(family: &str) -> Vec<String> {
    match family {
        LIT_TS_STRING => vec![kind_name(Kind::StringLiteral).to_string()],
        LIT_TS_TEMPLATE => vec![
            kind_name(Kind::NoSubstitutionTemplateLiteral).to_string(),
            kind_name(Kind::TemplateExpression).to_string(),
        ],
        f => vec![f.to_string()],
    }
}

/// A child as node.getChildren() has it: a node, a SyntaxList of a node array, or a token scanned between them.
enum Item {
    Node(P<Node>),
    List(u32, u32, Vec<P<Node>>),
    Token(Kind, u32, u32),
}

fn npos(n: P<Node>) -> u32 {
    n.pos().expect_source("parsed node")
}

fn nend(n: P<Node>) -> u32 {
    n.end().expect_source("parsed node")
}

impl Item {
    fn kind(&self) -> Kind {
        match self {
            Item::Node(n) => n.kind(),
            Item::List(..) => Kind::SyntaxList,
            Item::Token(k, ..) => *k,
        }
    }
}

struct TsTrees {
    sf: P<SourceFile>,
    text: &'static str,
    scanner: Scanner,
    keep_ts: bool,
}

type Kids = Vec<(Option<&'static str>, Item)>;

impl TsTrees {
    fn tree(sf: P<SourceFile>, keep_ts: bool) -> Tree {
        let mut scanner = Scanner::new();
        scanner.set_script_target(ScriptTarget::ES_NEXT);
        scanner.set_text(sf.text());
        let mut t = TsTrees {
            sf,
            text: sf.text(),
            scanner,
            keep_ts,
        };
        let root = t.build(Item::Node(sf.as_node()), None);
        let mut nodes = Vec::new();
        flatten(root, None, &mut nodes);
        Tree {
            nodes,
            src: sf.text().to_string(),
            units: None,
        }
    }

    /// addSyntheticNodes: the tokens between pos and end.
    fn tokens(&mut self, mut pos: u32, end: u32, out: &mut Kids) {
        self.scanner.reset_token_state(pos);
        while pos < end {
            let token = self.scanner.scan();
            let text_pos = self.scanner.token_end();
            if text_pos <= end {
                if token == Kind::Identifier {
                    continue;
                }
                out.push((None, Item::Token(token, pos, text_pos)));
            }
            pos = text_pos;
            if token == Kind::EndOfFile {
                break;
            }
        }
    }

    /// node.getChildren(): none for tokens and identifiers; otherwise the syntax children with the tokens around them.
    fn kids(&mut self, item: &Item) -> Kids {
        let mut out = Vec::new();
        match item {
            Item::Token(..) => {}
            Item::Node(n) if n.kind() < Kind::FIRST_NODE => {}
            Item::Node(n) => {
                let mut pos = npos(*n);
                for (name, c) in fields(*n) {
                    let (cp, ce, it) = match c {
                        Child::Node(c) => (npos(c), nend(c), Item::Node(c)),
                        Child::List(p, e, ns) => (p, e, Item::List(p, e, ns)),
                    };
                    self.tokens(pos, cp, &mut out);
                    out.push((Some(name), it));
                    pos = ce;
                }
                self.tokens(pos, nend(*n), &mut out);
            }
            Item::List(p, e, ns) => {
                let mut pos = *p;
                for n in ns {
                    self.tokens(pos, npos(*n), &mut out);
                    out.push((None, Item::Node(*n)));
                    pos = nend(*n);
                }
                self.tokens(pos, *e, &mut out);
            }
        }
        out
    }

    /// node.getStart(sf).
    fn start(&self, item: &Item, kids: &Kids) -> u32 {
        match item {
            Item::Node(n) if n.kind() == Kind::SourceFile => 0,
            Item::Node(n) => get_token_pos_of_node(*n, self.sf, false),
            Item::List(p, ..) => match kids.first() {
                Some((_, k)) => self.start(k, &Vec::new()),
                None => skip_trivia(self.text, *p),
            },
            Item::Token(k, p, e) => {
                if p == e && *k != Kind::EndOfFile {
                    *p
                } else {
                    skip_trivia(self.text, *p)
                }
            }
        }
    }

    fn build(&mut self, item: Item, field: Option<&'static str>) -> B {
        let kids = self.kids(&item);
        let start = self.start(&item, &kids);
        let kind = item.kind();
        let end = match &item {
            Item::Node(n) => nend(*n),
            Item::List(_, e, _) | Item::Token(_, _, e) => *e,
        };
        let (line, col) = get_ecma_line_and_utf16_character_of_position(&*self.sf, start);
        let (end_line, _) = get_ecma_line_and_utf16_character_of_position(&*self.sf, end);
        let (lit, cooked, ts) = match &item {
            Item::Node(n) => {
                let lit = match kind {
                    Kind::StringLiteral => Some(Lit {
                        family: LIT_TS_STRING.into(),
                        prefix: String::new(),
                        content: Some(n.text().to_string()),
                    }),
                    Kind::NoSubstitutionTemplateLiteral => Some(Lit {
                        family: LIT_TS_TEMPLATE.into(),
                        prefix: String::new(),
                        content: Some(n.text().to_string()),
                    }),
                    Kind::TemplateExpression => Some(Lit {
                        family: LIT_TS_TEMPLATE.into(),
                        prefix: String::new(),
                        content: None,
                    }),
                    _ => None,
                };
                let cooked = (kind == Kind::StringLiteral).then(|| n.text().to_string());
                (lit, cooked, self.keep_ts.then_some(*n))
            }
            _ => (None, None, None),
        };
        let named = !((Kind::OpenBraceToken..=Kind::CaretEqualsToken).contains(&kind)
            || (Kind::FIRST_KEYWORD..=Kind::LAST_KEYWORD).contains(&kind));
        let leaf = kids.is_empty();
        let mut built = Vec::new();
        for (f, k) in kids {
            if ts_dropped(k.kind()) {
                continue;
            }
            built.push(self.build(k, f));
        }
        B {
            g: G {
                kind: kind_name(kind),
                field,
                named,
                leaf,
                start: start as usize,
                end: end as usize,
                line: line as i64 + 1,
                col: col as i64 + 1,
                end_line: end_line as i64 + 1,
                kids: Vec::new(),
                parent: None,
                lit,
                ts,
                cooked,
            },
            kids: built,
        }
    }
}

/// A standalone parse of a TS/JS text, freed afterwards: the tree (without compiler nodes) and whether it has
/// parse errors.
fn standalone_ts(abs: &str, src: &str) -> (Tree, bool) {
    let region = tsrs_core::arena::Region::new_scratch(64 << 10);
    let _scratch = region.enter_scratch();
    let opts = SourceFileParseOptions {
        file_name: abs.to_string(),
        path: tspath::Path::new(abs),
        ..Default::default()
    };
    let sf = tsrs_parser::parse_source_file(
        opts,
        src,
        tsrs_core::ensure_script_kind_from_file_name(abs),
    );
    let error = !sf.diagnostics().is_empty();
    (TsTrees::tree(sf, false), error)
}

// --- tree-sitter trees ------------------------------------------------------------------------------------------

const SYNTAX_DROP: &[&str] = &[",", ";", "(", ")", "{", "}", "[", "]", ":", "."];
const STRING_TYPES: &[&str] = &[
    "string",
    "string_literal",
    "interpreted_string_literal",
    "raw_string_literal",
    "template_string",
    "encapsed_string",
    "line_string_literal",
    "multi_line_string_literal",
];
const QUOTES: &[&str] = &["'''", "\"\"\"", "'", "\"", "`"];

/// s.replace(/^('''|"""|'|"|`)|('''|"""|'|"|`)$/g, "").
fn strip_quotes(s: &str) -> String {
    let lead = QUOTES
        .iter()
        .find(|q| s.starts_with(**q))
        .map_or(0, |q| q.len());
    let rest = &s[lead..];
    let tail = QUOTES
        .iter()
        .filter(|q| rest.ends_with(**q))
        .map(|q| q.len())
        .max()
        .unwrap_or(0);
    rest[..rest.len() - tail].to_string()
}

fn build_syntax(n: tsx::Node, field: Option<&'static str>) -> B {
    let kind = n.kind();
    let lit = STRING_TYPES.contains(&kind).then(|| {
        let text = n.text();
        let plen = text.bytes().take_while(u8::is_ascii_alphabetic).count();
        Lit {
            family: kind.to_string(),
            prefix: text[..plen].to_ascii_lowercase(),
            content: Some(strip_quotes(&text[plen..])),
        }
    });
    let (s, e) = (n.start_pos(), n.end_pos());
    let mut kids = Vec::new();
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind().contains("comment")
            || (!c.is_named()
                && (SYNTAX_DROP.contains(&c.kind()) || js::trim(&c.text()).is_empty()))
        {
            continue;
        }
        kids.push(build_syntax(c, n.field_name_for_child(i)));
    }
    B {
        g: G {
            kind,
            field,
            named: n.is_named(),
            leaf: n.child_count() == 0,
            start: n.start(),
            end: n.end(),
            line: s.row as i64 + 1,
            col: s.column as i64 + 1,
            end_line: e.row as i64 + 1,
            kids: Vec::new(),
            parent: None,
            lit,
            ts: None,
            cooked: None,
        },
        kids,
    }
}

/// A tree-sitter parse: the tree and whether it has errors.
fn parse_syntax(lang: &str, src: &str) -> Result<(Tree, bool), String> {
    let t = tsx::parse(lang, src)?;
    let root = t.root();
    let error = root.has_error();
    let b = build_syntax(root, None);
    let mut nodes = Vec::new();
    flatten(b, None, &mut nodes);
    Ok((
        Tree {
            nodes,
            src: src.to_string(),
            units: Some(root.source_units().to_vec()),
        },
        error,
    ))
}

// --- patterns ---------------------------------------------------------------------------------------------------

fn mv_of(s: &str) -> Option<(String, bool)> {
    let m = skim_core::re!("^__mv(s?)_([A-Z0-9_]*)$").exec(s)?;
    Some((
        m.get(2).unwrap_or_default(),
        m.get(1).is_some_and(|x| x == "s"),
    ))
}

/// A target leaf's text for comparison: a TS string literal by its value, a tree-sitter string start token by its
/// lowercased prefix.
fn leaf_text(t: &Tree, i: usize) -> String {
    if let Some(c) = &t.nodes[i].cooked {
        return js::quote(c);
    }
    let s = t.text(i);
    match skim_core::re!("^([A-Za-z]*)('''|\"\"\"|'|\")$").exec(&s) {
        Some(q) => format!("{}\"", js::to_lower(&q.get(1).unwrap_or_default())),
        None => s,
    }
}

pub struct Pat {
    kind: &'static str,
    leaf: bool,
    leaf_text: String,
    text: String,
    mv: Option<(String, bool)>,
    lit: Option<(String, String, String)>,
    kids: Vec<Pat>,
    /// Fields and kinds of the children, for the children a target may have beyond the pattern.
    fields: HashSet<&'static str>,
    kinds: HashSet<&'static str>,
}

fn to_pat(t: &Tree, i: usize) -> Pat {
    let n = &t.nodes[i];
    let text = t.text(i);
    let m = mv_of(&skim_core::re!(";$").replace_first(&collapse(&text), ""));
    let lm = n
        .lit
        .as_ref()
        .and_then(|l| l.content.as_ref())
        .and_then(|c| mv_of(js::trim(c)));
    let kids = if m.is_some() || lm.is_some() {
        vec![]
    } else {
        n.kids.iter().map(|k| to_pat(t, *k)).collect()
    };
    Pat {
        kind: n.kind,
        leaf: n.leaf,
        leaf_text: leaf_text(t, i),
        text,
        lit: lm.and_then(|(name, _)| {
            n.lit
                .as_ref()
                .map(|l| (name, l.family.clone(), l.prefix.clone()))
        }),
        mv: m,
        kids,
        fields: n.kids.iter().filter_map(|k| t.nodes[*k].field).collect(),
        kinds: n.kids.iter().map(|k| t.nodes[*k].kind).collect(),
    }
}

/// Pattern text with metavariables as identifiers every parser accepts.
fn substitute(snippet: &str) -> String {
    let s = skim_core::re!(r"\$\$\$([A-Z_][A-Z0-9_]*)?", "g").replace_with(snippet, |c| {
        format!("__mvs_{}", c.get(1).unwrap_or_default())
    });
    skim_core::re!(r"\$([A-Z_][A-Z0-9_]*)", "g")
        .replace_with(&s, |c| format!("__mv_{}", c.get(1).unwrap_or_default()))
}

/// Code around a snippet so that it parses as an expression, statement or declaration of the language.
fn wrappers(lang: &str) -> &'static [(&'static str, &'static str)] {
    match lang {
        "typescript" | "javascript" => &[("", ""), ("(", ")"), ("class _P {\n", "\n}")],
        "go" => &[
            ("package _p\nfunc _() {\n", "\n}"),
            ("package _p\n", ""),
            ("package _p\nvar _ = ", ""),
        ],
        "java" => &[
            ("", ""),
            ("", ";"),
            ("class _P {\n", "\n}"),
            ("class _P { void _m() {\n", "\n} }"),
        ],
        "kotlin" => &[("", ""), ("class _P {\n", "\n}"), ("fun _f() {\n", "\n}")],
        "swift" => &[("", ""), ("class _P {\n", "\n}"), ("func _f() {\n", "\n}")],
        "scala" => &[
            ("", ""),
            ("object _P {\n  def _m = {\n", "\n  }\n}"),
            ("object _P {\n", "\n}"),
        ],
        "dart" => &[
            ("", ""),
            ("void _f() {\n", "\n}"),
            ("void _f() {\n", ";\n}"),
            ("class _P {\n", "\n}"),
        ],
        "elixir" => &[("", ""), ("defmodule P_ do\n", "\nend")],
        "lua" => &[("", ""), ("local _ = ", ""), ("function _f()\n", "\nend")],
        _ => &[("", "")],
    }
}

fn compile_snippet(snippet: &str, lang: &str, at: &str) -> Result<Pat, String> {
    let body = js::trim(&substitute(snippet)).to_string();
    let body_nosemi = skim_core::re!(";$").replace_first(&body, "");
    for (before, after) in wrappers(lang) {
        let src = format!("{before}{body}{after}");
        let (tree, error) = if is_ts_family(lang) {
            standalone_ts("/pattern.ts", &src)
        } else if is_syntax(lang) {
            parse_syntax(lang, &src)?
        } else {
            break;
        };
        if error {
            continue;
        }
        let start = tree.len_of(before);
        let ends = [
            start + tree.len_of(&body),
            start + tree.len_of(&body_nosemi),
        ];
        let mut best: Option<(usize, usize)> = None;
        for (i, n) in tree.nodes.iter().enumerate() {
            // the root spans any snippet a wrapper leaves bare; it is never the snippet's own node
            if n.parent.is_none() || n.start != start || !ends.contains(&n.end) {
                continue;
            }
            let mut depth = 0;
            let mut p = n.parent;
            while let Some(x) = p {
                depth += 1;
                p = tree.nodes[x].parent;
            }
            if best.is_none_or(|(_, d)| depth > d) {
                best = Some((i, depth));
            }
        }
        if let Some((i, _)) = best {
            return Ok(to_pat(&tree, i));
        }
    }
    Err(format!(
        "{at}: {} does not parse as one {lang} expression, statement or declaration",
        js::quote(snippet)
    ))
}

pub enum Formula {
    Pat(Pat),
    Any(Vec<Formula>),
    All(Vec<Formula>, Vec<Formula>),
}

fn compile_formula(f: &Value, lang: &str, at: &str) -> Result<Formula, String> {
    if let Some(s) = f.as_str() {
        return Ok(Formula::Pat(compile_snippet(s, lang, at)?));
    }
    let o = f.as_object().ok_or("pattern formula")?;
    if let Some(any) = o.get("any") {
        return Ok(Formula::Any(
            any.as_array()
                .unwrap_or_default()
                .iter()
                .map(|x| compile_formula(x, lang, at))
                .collect::<Result<_, _>>()?,
        ));
    }
    let (mut pos, mut neg) = (Vec::new(), Vec::new());
    for x in o.get("all").and_then(Value::as_array).unwrap_or_default() {
        match x.as_object().and_then(|o| o.get("not")) {
            Some(not) => neg.push(compile_formula(not, lang, at)?),
            None => pos.push(compile_formula(x, lang, at)?),
        }
    }
    if pos.is_empty() {
        return Err(format!("{at}: all needs at least one positive pattern"));
    }
    Ok(Formula::All(pos, neg))
}

/// Node kinds a formula can match at; None when any kind can (a bare metavariable).
fn root_kinds(f: &Formula) -> Option<HashSet<String>> {
    match f {
        Formula::Pat(p) => {
            if p.mv.is_some() {
                return None;
            }
            if let Some((_, family, _)) = &p.lit {
                return Some(lit_kinds(family).into_iter().collect());
            }
            Some(HashSet::from([p.kind.to_string()]))
        }
        Formula::All(pos, _) => root_kinds(&pos[0]),
        Formula::Any(of) => {
            let mut out = HashSet::new();
            for x in of {
                out.extend(root_kinds(x)?);
            }
            Some(out)
        }
    }
}

fn formula_names(f: &Value, out: &mut HashSet<String>) {
    if let Some(s) = f.as_str() {
        let re = skim_core::re!(r"\$(?:\$\$)?([A-Z_][A-Z0-9_]*)", "g");
        let mut at = 0;
        while let Some(m) = re.exec_at(s, at) {
            out.insert(m.get(1).unwrap_or_default());
            at = if m.end() == m.start() {
                m.end() + 1
            } else {
                m.end()
            };
        }
    } else if let Some(o) = f.as_object() {
        if let Some(any) = o.get("any") {
            for x in any.as_array().unwrap_or_default() {
                formula_names(x, out);
            }
        } else {
            for x in o.get("all").and_then(Value::as_array).unwrap_or_default() {
                formula_names(x.as_object().and_then(|o| o.get("not")).unwrap_or(x), out);
            }
        }
    }
}

// --- required words --------------------------------------------------------------------------------------------

/// Words a file must contain for a formula to match in it: a pattern's identifier-shaped leaves (not metavariables)
/// occur in any file it matches. True: no word is required.
#[derive(Clone, Debug, PartialEq)]
pub enum Need {
    True,
    Word(String),
    And(Vec<Need>),
    Or(Vec<Need>),
}

fn pat_need(p: &Pat) -> Need {
    fn visit(q: &Pat, words: &mut Vec<String>) {
        if q.mv.is_some() || q.lit.is_some() {
            return;
        }
        if q.leaf
            && skim_core::re!(r"^[A-Za-z_$][\w$]*$").test(&q.text)
            && !q.text.starts_with("__mv")
            && !words.contains(&q.text)
        {
            words.push(q.text.clone());
        }
        for k in &q.kids {
            visit(k, words);
        }
    }
    let mut words = Vec::new();
    visit(p, &mut words);
    js::sort_strings(&mut words);
    and(words.into_iter().map(Need::Word).collect())
}

fn and(of: Vec<Need>) -> Need {
    let mut real: Vec<Need> = of.into_iter().filter(|n| *n != Need::True).collect();
    match real.len() {
        0 => Need::True,
        1 => real.pop().unwrap(),
        _ => Need::And(real),
    }
}

fn formula_need(f: &Formula) -> Need {
    match f {
        Formula::Pat(p) => pat_need(p),
        Formula::All(pos, _) => and(pos.iter().map(formula_need).collect()),
        Formula::Any(of) => {
            let mut of: Vec<Need> = of.iter().map(formula_need).collect();
            if of.contains(&Need::True) {
                return Need::True;
            }
            if of.len() == 1 {
                of.pop().unwrap()
            } else {
                Need::Or(of)
            }
        }
    }
}

/// Words a where regex of the form ^word$ or ^(word|word|...)$ requires; True for any other regex.
fn where_need(source: &str) -> Need {
    let Some(m) =
        skim_core::re!(r"^\^(?:\(((?:[\w]|\\\$)+(?:\|(?:[\w]|\\\$)+)*)\)|((?:[\w]|\\\$)+))\$$")
            .exec(source)
    else {
        return Need::True;
    };
    let words: Vec<String> = m
        .get(1)
        .or_else(|| m.get(2))
        .unwrap_or_default()
        .split('|')
        .map(|w| w.replace("\\$", "$"))
        .collect();
    if words.len() == 1 {
        Need::Word(words[0].clone())
    } else {
        Need::Or(words.into_iter().map(Need::Word).collect())
    }
}

pub fn satisfies(need: &Need, src: &str) -> bool {
    match need {
        Need::True => true,
        Need::Word(w) => src.contains(w.as_str()),
        Need::And(of) => of.iter().all(|n| satisfies(n, src)),
        Need::Or(of) => of.iter().any(|n| satisfies(n, src)),
    }
}

// --- matching ---------------------------------------------------------------------------------------------------

type Binds = BTreeMap<String, Vec<usize>>;

fn bind(t: &Tree, name: &str, nodes: &[usize], b: &Binds) -> Option<Binds> {
    if name.is_empty() || name == "_" {
        return Some(b.clone());
    }
    if let Some(had) = b.get(name) {
        return (collapse(&t.span_text(had)) == collapse(&t.span_text(nodes))).then(|| b.clone());
    }
    let mut b = b.clone();
    b.insert(name.to_string(), nodes.to_vec());
    Some(b)
}

/// Unfielded tree-sitter children a pattern may leave out.
const OPTIONAL_KINDS: &[&str] = &["modifiers", "decorator", "annotation", "marker_annotation"];

/// Children of t to match against p's: children in fields p leaves out are skipped, with the tokens around them.
fn relevant_kids(p: &Pat, t: &Tree, i: usize) -> Vec<usize> {
    let kids = &t.nodes[i].kids;
    let skipped: Vec<bool> = kids
        .iter()
        .map(|k| {
            let k = &t.nodes[*k];
            k.field.is_some_and(|f| !p.fields.contains(f))
                || (OPTIONAL_KINDS.contains(&k.kind) && !p.kinds.contains(k.kind))
        })
        .collect();
    if !skipped.contains(&true) {
        return kids.clone();
    }
    kids.iter()
        .enumerate()
        .filter(|(j, k)| {
            if skipped[*j] {
                return false;
            }
            let beside = (*j > 0 && skipped[j - 1]) || skipped.get(j + 1) == Some(&true);
            let k = &t.nodes[**k];
            !(beside && !k.named && k.field.is_none() && !p.kinds.contains(k.kind))
        })
        .map(|(_, k)| *k)
        .collect()
}

fn match_node(p: &Pat, t: &Tree, i: usize, b: &Binds) -> Option<Binds> {
    if let Some((name, _)) = &p.mv {
        return bind(t, name, &[i], b);
    }
    let n = &t.nodes[i];
    if let Some((name, family, prefix)) = &p.lit {
        return match &n.lit {
            Some(l) if l.family == *family && l.prefix == *prefix => bind(t, name, &[i], b),
            _ => None,
        };
    }
    if p.kind != n.kind {
        return None;
    }
    if p.leaf {
        return (n.leaf && p.leaf_text == leaf_text(t, i)).then(|| b.clone());
    }
    match_seq(&p.kids, t, &relevant_kids(p, t, i), 0, 0, b)
}

fn match_seq(ps: &[Pat], t: &Tree, ts: &[usize], i: usize, j: usize, b: &Binds) -> Option<Binds> {
    if i == ps.len() {
        return (j == ts.len()).then(|| b.clone());
    }
    let p = &ps[i];
    if let Some((name, true)) = &p.mv {
        for k in j..=ts.len() {
            if let Some(b2) = bind(t, name, &ts[j..k], b)
                && let Some(r) = match_seq(ps, t, ts, i + 1, k, &b2)
            {
                return Some(r);
            }
        }
        return None;
    }
    if j == ts.len() {
        return None;
    }
    let b2 = match_node(p, t, ts[j], b)?;
    match_seq(ps, t, ts, i + 1, j + 1, &b2)
}

fn match_at(f: &Formula, t: &Tree, i: usize, b: &Binds) -> Option<Binds> {
    match f {
        Formula::Pat(p) => match_node(p, t, i, b),
        Formula::Any(of) => of.iter().find_map(|x| match_at(x, t, i, b)),
        Formula::All(pos, neg) => {
            let mut cur = b.clone();
            for x in pos {
                cur = match_at(x, t, i, &cur)?;
            }
            if neg.iter().any(|x| match_at(x, t, i, &cur).is_some()) {
                None
            } else {
                Some(cur)
            }
        }
    }
}

// --- rules ------------------------------------------------------------------------------------------------------

struct Where {
    name: String,
    regex: Option<JsRegex>,
    ty: Option<JsRegex>,
}

pub struct CompiledRule {
    rule: Value,
    id: String,
    language: String,
    formula: Formula,
    kinds: Option<HashSet<String>>,
    inside: Option<Formula>,
    not_inside: Option<Formula>,
    wheres: Vec<Where>,
    redact: Vec<String>,
    /// Words a file must contain to hold a match: the main formula's and the inside formula's.
    pub need: Need,
}

fn bare(name: &str) -> String {
    name.strip_prefix('$').unwrap_or(name).to_string()
}

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(k))
}

fn str_of(v: &Value, k: &str) -> String {
    field(v, k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub fn compile_pattern_rule(rule: &Value) -> Result<CompiledRule, String> {
    let (id, language) = (str_of(rule, "id"), str_of(rule, "language"));
    let at = format!("pattern rule {id} ({language})");
    let main = match (
        field(rule, "pattern"),
        field(rule, "any"),
        field(rule, "all"),
    ) {
        (Some(p), _, _) => p.clone(),
        (None, Some(any), _) => {
            Value::Object([("any".to_string(), any.clone())].into_iter().collect())
        }
        (None, None, all) => Value::Object(
            [(
                "all".to_string(),
                all.cloned().unwrap_or(Value::Array(vec![])),
            )]
            .into_iter()
            .collect(),
        ),
    };
    let mut names = HashSet::new();
    formula_names(&main, &mut names);
    if let Some(inside) = field(rule, "inside") {
        formula_names(inside, &mut names);
    }
    let wheres_raw: Vec<(String, Value)> = field(rule, "where")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k, v.clone())).collect())
        .unwrap_or_default();
    let redacts: Vec<String> = field(rule, "redact")
        .and_then(Value::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    for n in wheres_raw.iter().map(|(k, _)| k).chain(redacts.iter()) {
        if !names.contains(&bare(n)) {
            return Err(format!(
                "{at}: {n} is not a metavariable of pattern or inside"
            ));
        }
    }
    let formula = compile_formula(&main, &language, &at)?;
    let inside = field(rule, "inside")
        .map(|f| compile_formula(f, &language, &at))
        .transpose()?;
    let mut needs = vec![
        formula_need(&formula),
        inside.as_ref().map_or(Need::True, formula_need),
    ];
    for (_, w) in &wheres_raw {
        needs.push(
            field(w, "regex")
                .and_then(Value::as_str)
                .map_or(Need::True, where_need),
        );
    }
    let need = and(needs);
    let not_inside = field(rule, "notInside")
        .map(|f| compile_formula(f, &language, &at))
        .transpose()?;
    let mut wheres = Vec::new();
    for (n, w) in &wheres_raw {
        let re = |k: &str| {
            field(w, k)
                .and_then(Value::as_str)
                .map(where_regex)
                .transpose()
        };
        wheres.push(Where {
            name: bare(n),
            regex: re("regex")?,
            ty: re("type")?,
        });
    }
    // regexes first: they are cheap and rule out most candidates before a type lookup
    wheres.sort_by_key(|w| w.ty.is_some());
    let mut redact = Vec::new();
    for r in &redacts {
        let b = bare(r);
        if !redact.contains(&b) {
            redact.push(b);
        }
    }
    Ok(CompiledRule {
        rule: rule.clone(),
        id,
        language,
        kinds: root_kinds(&formula),
        formula,
        inside,
        not_inside,
        wheres,
        redact,
        need,
    })
}

struct PatternMatch {
    start: usize,
    binds: Binds,
}

/// Matches of a rule in one parsed file, in source order.
fn matches(
    r: &CompiledRule,
    t: &Tree,
    type_of: &mut dyn FnMut(&Tree, &[usize]) -> Option<String>,
) -> Vec<PatternMatch> {
    let mut where_ok = |b: &Binds| -> bool {
        r.wheres.iter().all(|w| {
            let Some(nodes) = b.get(&w.name) else {
                return false;
            };
            if let Some(re) = &w.regex
                && !re.test(&t.span_text(nodes))
            {
                return false;
            }
            if let Some(re) = &w.ty {
                match type_of(t, nodes) {
                    Some(ty) if re.test(&ty) => {}
                    _ => return false,
                }
            }
            true
        })
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let none = Binds::new();
    for i in 0..t.nodes.len() {
        let n = &t.nodes[i];
        if r.kinds.as_ref().is_some_and(|k| !k.contains(n.kind)) {
            continue;
        }
        let Some(b) = match_at(&r.formula, t, i, &none) else {
            continue;
        };
        if let Some(ni) = &r.not_inside {
            let mut a = Some(i);
            let mut excluded = false;
            while let (Some(x), false) = (a, excluded) {
                excluded = match_at(ni, t, x, &b).is_some();
                a = t.nodes[x].parent;
            }
            if excluded {
                continue;
            }
        }
        let mut ok = None;
        if let Some(inside) = &r.inside {
            let mut a = Some(i);
            while let (Some(x), None) = (a, &ok) {
                if let Some(b2) = match_at(inside, t, x, &b)
                    && where_ok(&b2)
                {
                    ok = Some(b2);
                }
                a = t.nodes[x].parent;
            }
        } else if where_ok(&b) {
            ok = Some(b);
        }
        let Some(ok) = ok else { continue };
        if !seen.insert((n.start, n.end)) {
            continue;
        }
        out.push(PatternMatch {
            start: i,
            binds: ok,
        });
    }
    out
}

/// Rule language and file language: TS and JS rules apply to both (one parser).
fn applies(rule_lang: &str, file_lang: &str) -> bool {
    rule_lang == file_lang || (is_ts_family(rule_lang) && is_ts_family(file_lang))
}

const PATTERN_CAVEAT: &str = "structural match on the parse tree: no data flow; type constraints come from the TS checker or the scope resolver";

fn se(e: crate::store::StoreError) -> String {
    e.to_string()
}

/// Findings of the built-in pattern pack and the patterns of .skim-rules.yaml (rule ids pattern:<id>) over the
/// indexed files. Every rule is compiled first, so a pattern that does not parse fails the run whatever the files.
/// A file's findings are cached under its content hash, or its Merkle hash when a rule for its language constrains a
/// type (types come from the files it imports); a cached file is neither read nor parsed.
pub fn pattern_findings(
    ws: &Workspace,
    store: &Store,
    source: &SourceView,
    config: &RulesConfig,
) -> Result<PhaseFindings<FindingFact>, String> {
    let mut rules: Vec<Value> = Vec::new();
    if matches!(config.get("builtinPatterns"), Value::Bool(true)) {
        rules.extend(builtin_patterns().iter().cloned());
    }
    rules.extend(
        config
            .get("patterns")
            .as_array()
            .unwrap_or_default()
            .iter()
            .cloned(),
    );
    if rules.is_empty() {
        return Ok(PhaseFindings {
            findings: vec![],
            analyzed: vec![],
        });
    }
    let indexed = store.files().map_err(se)?;
    let files: Vec<_> = indexed
        .iter()
        .filter(|f| {
            rules
                .iter()
                .any(|r| applies(&str_of(r, "language"), &f.language))
        })
        .collect();
    let compiled: Vec<CompiledRule> = rules
        .iter()
        .map(compile_pattern_rule)
        .collect::<Result<_, _>>()?;
    let settings = Value::Array(vec![
        Value::Array(rules.clone()),
        Value::str(TS_VERSION),
        Value::str(GRAMMAR_VERSION),
    ]);
    let mut cache = CheckCache::new(ws, store, "pattern", &settings)?;
    let mut catalog: Option<Rc<Catalog>> = None;
    let mut syntax_projects: HashMap<String, Rc<SyntaxProject>> = HashMap::new();
    let mut out: Vec<FindingFact> = Vec::new();
    for f in &files {
        let own: Vec<&CompiledRule> = compiled
            .iter()
            .filter(|c| applies(&c.language, &f.language))
            .collect();
        if own.is_empty() {
            continue;
        }
        let typed = own.iter().any(|c| c.wheres.iter().any(|w| w.ty.is_some()));
        let hash = if typed {
            &f.merkle_hash
        } else {
            &f.content_hash
        };
        if let Some(rows) = cache.get(&f.path, hash) {
            out.extend(rows.iter().map(from_js::finding));
            continue;
        }
        let is_ts = is_ts_family(&f.language);
        let path = ws.abs_path(&f.path)?;
        let src = crate::fsx::read_utf8(Path::new(&path))?;
        // findings are cached under the indexed text's hash: they are of that text or of none
        if skim_core::model::sha256(&src) != f.content_hash {
            return Err(crate::cite::stale(&f.path, "changed since it was indexed").to_string());
        }
        // a rule whose required words the file lacks cannot match in it: a file no rule can match is not parsed
        let live: Vec<&CompiledRule> = own
            .into_iter()
            .filter(|c| satisfies(&c.need, &src))
            .collect();
        if live.is_empty() {
            cache.set(&f.path, hash, vec![]);
            continue;
        }
        let mut found: Vec<FindingFact> = Vec::new();
        if is_ts && !typed {
            // without a type constraint the checker is not needed: a standalone parse, freed after this file
            let (tree, _) = standalone_ts(&path, &src);
            for c in &live {
                for m in matches(c, &tree, &mut |_, _| None) {
                    found.push(finding(c, &f.path, true, &tree, &m));
                }
            }
        } else if is_ts {
            let project = source.loaded(&f.path)?;
            let tree = TsTrees::tree(project.source_file(&f.path)?, true);
            let mut checker = None;
            let mut type_of = |t: &Tree, nodes: &[usize]| -> Option<String> {
                if nodes.len() != 1 {
                    return None;
                }
                let Some(n) = t.nodes[nodes[0]].ts else {
                    return Some("any".to_string());
                };
                if checker.is_none() {
                    checker = Some(project.checker(&f.path).ok()?);
                }
                let c = checker.as_mut().unwrap();
                let ty = c.get_type_at_location(n);
                Some(c.type_to_string_exported(ty))
            };
            for c in &live {
                for m in matches(c, &tree, &mut type_of) {
                    found.push(finding(c, &f.path, true, &tree, &m));
                }
            }
        } else if is_syntax(&f.language) {
            let (tree, _) = parse_syntax(&f.language, &src)?;
            let file = f.path.clone();
            let mut type_of = |t: &Tree, nodes: &[usize]| -> Option<String> {
                let (a, b) = (nodes.first()?, nodes.last()?);
                let wp = ws.project_of(&file)?;
                let sp = match syntax_projects.get(&wp.name) {
                    Some(sp) => sp.clone(),
                    None => {
                        let cat = catalog
                            .get_or_insert_with(|| Rc::new(compile_catalog(config)))
                            .clone();
                        let all: Vec<String> = discover_files(ws, wp)
                            .ok()?
                            .into_iter()
                            .map(|x| format!("{}{x}", wp.prefix))
                            .collect();
                        let (root, prefix) = (PathBuf::from(&wp.root), wp.prefix.clone());
                        let abs = Box::new(move |x: &str| root.join(&x[prefix.len()..]));
                        let sp = Rc::new(
                            SyntaxProject::new(&wp.prefix, &all, abs, cat).with_compile_db(
                                crate::lang::compile_db::load(&wp.root, &wp.prefix),
                            ),
                        );
                        syntax_projects.insert(wp.name.clone(), sp.clone());
                        sp
                    }
                };
                sp.type_at(&file, t.nodes[*a].start, t.nodes[*b].end)
            };
            for c in &live {
                for m in matches(c, &tree, &mut type_of) {
                    found.push(finding(c, &f.path, false, &tree, &m));
                }
            }
        } else {
            continue;
        }
        cache.set(
            &f.path,
            hash,
            found.iter().map(FindingFact::to_js).collect(),
        );
        out.extend(found);
    }
    cache.save()?;
    Ok(PhaseFindings {
        findings: out,
        analyzed: cache.analyzed,
    })
}

/// Whether a pattern rule names values that are secrets.
pub fn redacts(rule: &Value) -> bool {
    field(rule, "redact")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
}

/// The rules that redact what they match, on or not, without their type conditions: a literal is concealed by its form.
pub fn redacting_rules(config: &RulesConfig) -> Result<Vec<CompiledRule>, String> {
    builtin_patterns()
        .iter()
        .chain(config.get("patterns").as_array().unwrap_or_default())
        .filter(|r| redacts(r))
        .map(|r| {
            let mut c = compile_pattern_rule(r)?;
            for w in &mut c.wheres {
                w.ty = None;
            }
            Ok(c)
        })
        .collect()
}

/// The byte ranges of a text these rules redact.
pub fn redacting_spans(
    rules: &[CompiledRule],
    file: &str,
    src: &str,
) -> Result<Vec<std::ops::Range<usize>>, String> {
    let Some(lang) = crate::lang::language_of(file) else {
        return Ok(vec![]);
    };
    let live: Vec<&CompiledRule> = rules
        .iter()
        .filter(|c| applies(&c.language, lang) && satisfies(&c.need, src))
        .collect();
    if live.is_empty() || !(is_ts_family(lang) || is_syntax(lang)) {
        return Ok(vec![]);
    }
    let (tree, _) = if is_ts_family(lang) {
        standalone_ts(&format!("/{file}"), src)
    } else {
        parse_syntax(lang, src)?
    };
    let byte = |n: usize| match &tree.units {
        Some(u) => String::from_utf16_lossy(&u[..n]).len(),
        None => n,
    };
    let mut out = Vec::new();
    for c in live {
        for m in matches(c, &tree, &mut |_, _| None) {
            for nodes in c.redact.iter().filter_map(|name| m.binds.get(name)) {
                if let (Some(a), Some(b)) = (nodes.first(), nodes.last()) {
                    out.push(byte(tree.nodes[*a].start)..byte(tree.nodes[*b].end));
                }
            }
        }
    }
    Ok(out)
}

fn finding(c: &CompiledRule, file: &str, is_ts: bool, t: &Tree, m: &PatternMatch) -> FindingFact {
    let rule_id = format!("pattern:{}", c.id);
    let n = &t.nodes[m.start];
    let location = Location {
        file: file.to_string(),
        start_line: n.line,
        end_line: n.end_line,
    };
    let raw = |name: &str| t.span_text(&m.binds[name]);
    let redacted = |name: &str| c.redact.iter().any(|r| r == name);
    let show = |name: &str| {
        if redacted(name) {
            redact(&raw(name))
        } else {
            cut(&collapse(&raw(name)), 80)
        }
    };
    let mut matched = t.text(m.start);
    for name in &c.redact {
        if m.binds.contains_key(name) && !raw(name).is_empty() {
            matched = matched
                .split(raw(name).as_str())
                .collect::<Vec<_>>()
                .join(&redact(&raw(name)));
        }
    }
    let mut keys: Vec<String> = m.binds.keys().cloned().collect();
    js::sort_strings(&mut keys);
    let bindings: Object = keys
        .iter()
        .map(|k| {
            (
                k.clone(),
                Value::str(if redacted(k) {
                    redact(&raw(k))
                } else {
                    cut(&collapse(&raw(k)), 200)
                }),
            )
        })
        .collect();
    let typed = c.wheres.iter().any(|w| w.ty.is_some());
    let message = skim_core::re!(r"\$([A-Z_][A-Z0-9_]*)", "g").replace_with(
        &str_of(&c.rule, "message"),
        |cap| {
            let name = cap.get(1).unwrap_or_default();
            if m.binds.contains_key(&name) {
                show(&name)
            } else {
                cap.get(0).unwrap_or_default()
            }
        },
    );
    let at = format!("{file}:{}:{}", n.line, n.col);
    let obj = |pairs: Vec<(&str, Value)>| {
        Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    };
    let source = match (is_ts, typed) {
        (true, true) => "type",
        (true, false) => "ast",
        (false, true) => "scope",
        (false, false) => "syntax",
    };
    let mut fact = FindingFact {
        id: finding_id(&rule_id, &location, &[format!("col:{}", n.col)]),
        rule_id,
        severity: str_of(&c.rule, "severity"),
        message,
        location,
        evidence: obj(vec![
            ("rule", Value::str(c.id.clone())),
            ("language", Value::str(c.language.clone())),
            (
                "match",
                obj(vec![
                    ("text", Value::str(cut(&collapse(&matched), 200))),
                    ("at", Value::str(at)),
                ]),
            ),
            ("bindings", Value::Object(bindings)),
            (
                "provenance",
                obj(vec![
                    ("source", Value::str(source)),
                    (
                        "confidence",
                        field(&c.rule, "confidence")
                            .cloned()
                            .unwrap_or(Value::Number(1.0)),
                    ),
                    ("detail", Value::str(PATTERN_CAVEAT)),
                ]),
            ),
        ]),
    };
    if c.redact.iter().any(|name| m.binds.contains_key(name))
        && let Value::Object(e) = &mut fact.evidence
    {
        e.insert("redacted".into(), Value::Bool(true));
    }
    fact
}
