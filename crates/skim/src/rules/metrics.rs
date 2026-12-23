//! Measured complexity of the function symbols of a file, from one parse of its indexed text: cyclomatic complexity
//! (after gocyclo and the ESLint complexity rule), cognitive complexity (after SonarSource's definition and gocognit)
//! and the deepest nesting of control structures. TS/JS are read with the compiler's parser, every other language with
//! a symbol grammar with its tree-sitter grammar (metrics::syntax). A nested function that is its own symbol is
//! measured on its own and counts nothing in its parent; a function literal that is not a symbol counts in the function
//! around it, one nesting level deeper. A function symbol gets no number, never zero, when its language has no
//! measurer, when it is declared without a body, when its text has a syntax error, or when the parse has no function
//! where the symbol starts. The same parse gives each function with a body the hash that says which are one body
//! (metrics::bodies).

use std::collections::{HashMap, HashSet};

use skim_core::model::SymbolFact;
use tsrs_ast::{Kind, Node, SourceFile, SourceFileParseOptions};
use tsrs_core::{P, tspath};

use crate::extract::util::{children, end, line_of, start};

mod bodies;
mod extent;
mod syntax;

/// Symbol kinds that are functions with a body to measure.
pub const FUNCTION_KINDS: &[&str] = &["function", "method", "arrow", "route-handler", "consumer"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    /// 1 + the decision points of the function's own body.
    pub cyclomatic: u32,
    /// One per break in linear flow, plus its nesting level for the nesting structures.
    pub cognitive: u32,
    /// Deepest nesting of control structures (0 without any).
    pub nesting: u32,
}

impl Metrics {
    /// A function before its body: one path through it.
    fn function() -> Metrics {
        Metrics {
            cyclomatic: 1,
            ..Metrics::default()
        }
    }

    fn structure(&mut self, nesting: u32, nested: bool) {
        self.cognitive += 1 + if nested { nesting } else { 0 };
        self.nesting = self.nesting.max(nesting + 1);
    }
}

/// The function symbols of one file: the metrics of those measured by symbol id, and those without a number.
#[derive(Debug, Default, PartialEq)]
pub struct Measurement {
    pub metrics: HashMap<String, Metrics>,
    /// The body of each function that has one, by symbol id: equal for two functions that differ in name, comments and
    /// layout alone (bodies).
    pub bodies: HashMap<String, String>,
    /// Declared without a body (an interface, abstract or protocol member, a prototype, a function head).
    pub bodyless: usize,
    /// Ids of functions whose text has a syntax error.
    pub unparsed: Vec<String>,
    /// Ids of function symbols where the parse has no function.
    pub unmatched: Vec<String>,
}

/// The function symbols of one file measured from one parse of its text; None for a language without a measurer.
pub fn measure(
    language: &str,
    path: &str,
    text: &str,
    symbols: &[&SymbolFact],
) -> Option<Measurement> {
    let mut bodies = HashMap::new();
    let mut m = read(language, path, text, symbols, &mut |id, tokens| {
        bodies.insert(id.to_string(), bodies::digest(&tokens));
    })?;
    m.bodies = bodies;
    Some(m)
}

/// The body tokens of one function (bodies), to look for it in other texts; None when the parse has no body for it.
pub(crate) fn body_tokens(
    language: &str,
    text: &str,
    symbols: &[&SymbolFact],
    of: &SymbolFact,
) -> Option<Vec<String>> {
    let mut out = None;
    read(language, &of.file, text, symbols, &mut |id, tokens| {
        if id == of.id {
            out = Some(tokens);
        }
    })?;
    out
}

pub(crate) use bodies::may_hold;
pub(crate) use extent::{Extent, extents, line_starts, shared};

/// measure, with the extent of each body (extent), to compare it with functions that are not parsed.
pub(crate) fn measure_extents(
    language: &str,
    path: &str,
    text: &str,
    symbols: &[&SymbolFact],
) -> Option<(Measurement, Vec<Extent>)> {
    let names: HashMap<&str, &str> = symbols
        .iter()
        .map(|s| (s.id.as_str(), s.name.as_str()))
        .collect();
    let (mut bodies, mut extents) = (HashMap::new(), Vec::new());
    let mut m = read(language, path, text, symbols, &mut |id, tokens| {
        extents.push(Extent::of_tokens(&tokens, names[id]));
        bodies.insert(id.to_string(), bodies::digest(&tokens));
    })?;
    m.bodies = bodies;
    Some((m, extents))
}

/// The body of a TS/JS function from a parse of its own text (own), not of its file; None when that is not known to read
/// it as the file does: the text alone has a syntax error or is not one function from end to end, it says yield, or it
/// says await and reads another way in an async function than in one that is not.
pub(crate) fn body_alone(symbol: &SymbolFact, own: &str) -> Option<String> {
    if own.contains("yield") {
        return None;
    }
    if !own.contains("await") {
        return body_within(symbol, own, "", "");
    }
    let body = body_within(symbol, own, "function p() {", "}")?;
    (body_within(symbol, own, "async () => {", "}")? == body).then_some(body)
}

fn body_within(symbol: &SymbolFact, own: &str, open: &str, close: &str) -> Option<String> {
    // an expression, a variable, a property, a class member, a declaration
    let around = [
        ("(", ")"),
        ("let ", ";"),
        ("({", "})"),
        ("class p {", "}"),
        ("", ""),
    ];
    around.iter().find_map(|(head, tail)| {
        let head = format!("{open}{head}");
        let mut alone = symbol.clone();
        (alone.range.start_line, alone.range.start_col) = (1, head.len() as i64 + 1);
        let mut w = Walker::new(&[&alone]);
        let mut body = None;
        let clean = typescript(
            &symbol.file,
            &format!("{head}{own}{tail}{close}"),
            &mut w,
            &mut |_, tokens| body = Some(bodies::digest(&tokens)),
        );
        let whole = w
            .functions
            .iter()
            .all(|f| (f.2, f.3) == (head.len(), head.len() + own.len()));
        body.filter(|_| clean && whole)
    })
}

fn read(
    language: &str,
    path: &str,
    text: &str,
    symbols: &[&SymbolFact],
    each: &mut dyn FnMut(&str, Vec<String>),
) -> Option<Measurement> {
    let mut w = Walker::new(symbols);
    match language {
        "typescript" | "javascript" => {
            typescript(path, text, &mut w, each);
        }
        _ => syntax::walk(language, text, &mut w, each)?,
    }
    let mut unmatched: Vec<String> = w.at.values().map(|id| id.to_string()).collect();
    unmatched.sort();
    w.unparsed.sort();
    Some(Measurement {
        metrics: w.out,
        bodies: HashMap::new(),
        bodyless: w.bodyless,
        unparsed: w.unparsed,
        unmatched,
    })
}

/// Walks the parsed text of a TS/JS file; whether it parsed without an error.
fn typescript(
    path: &str,
    text: &str,
    w: &mut Walker,
    each: &mut dyn FnMut(&str, Vec<String>),
) -> bool {
    let region = tsrs_core::arena::Region::new_scratch(64 << 10);
    let _scratch = region.enter_scratch();
    // the parser wants an absolute name; the logical path under a root gives its script kind
    let name = format!("/{path}");
    let opts = SourceFileParseOptions {
        file_name: name.clone(),
        path: tspath::Path::new(name.as_str()),
        ..Default::default()
    };
    let sf = tsrs_parser::parse_source_file(
        opts,
        text,
        tsrs_core::ensure_script_kind_from_file_name(&name),
    );
    let lines: HashSet<i64> = w.at.keys().map(|k| k.0).collect();
    let mut ts = Ts {
        w: &mut *w,
        sf,
        lines,
    };
    ts.visit(sf.as_node(), 0);
    bodies::ts(sf, &w.functions, each);
    sf.diagnostics().is_empty()
}

struct Walker<'a> {
    /// Function symbols not yet met, by their start (line, column), 1-based.
    at: HashMap<(i64, i64), &'a str>,
    names: HashMap<&'a str, &'a str>,
    /// The functions met that have a body: (id, name, start, end) in the offsets of the parse.
    functions: Vec<(String, String, usize, usize)>,
    out: HashMap<String, Metrics>,
    /// The function measured now, innermost last; the first collects code outside any symbol.
    stack: Vec<Metrics>,
    /// The node visited next is an operand of a && / || chain already counted.
    chained: bool,
    bodyless: usize,
    unparsed: Vec<String>,
}

impl<'a> Walker<'a> {
    fn new(symbols: &[&'a SymbolFact]) -> Walker<'a> {
        Walker {
            at: symbols
                .iter()
                .filter(|s| FUNCTION_KINDS.contains(&s.kind.as_str()))
                .map(|s| ((s.range.start_line, s.range.start_col), s.id.as_str()))
                .collect(),
            names: symbols
                .iter()
                .map(|s| (s.id.as_str(), s.name.as_str()))
                .collect(),
            functions: Vec::new(),
            out: HashMap::new(),
            stack: vec![Metrics::default()],
            chained: false,
            bodyless: 0,
            unparsed: Vec::new(),
        }
    }

    fn has_body(&mut self, id: &str, start: usize, end: usize) {
        let name = self.names.get(id).copied().unwrap_or_default();
        self.functions
            .push((id.to_string(), name.to_string(), start, end));
    }

    fn m(&mut self) -> &mut Metrics {
        self.stack
            .last_mut()
            .expect("the file level is never popped")
    }

    /// Runs of like boolean operators: a && b && c is one, a && b || c two.
    fn runs(ops: &[&str]) -> u32 {
        if ops.is_empty() {
            return 0;
        }
        1 + ops.windows(2).filter(|w| w[0] != w[1]).count() as u32
    }
}

struct Ts<'w, 'a> {
    w: &'w mut Walker<'a>,
    sf: P<SourceFile>,
    /// Lines a function symbol starts on: the column of a node is read only there (it costs the line's length).
    lines: HashSet<i64>,
}

fn is_function(k: Kind) -> bool {
    matches!(
        k,
        Kind::FunctionDeclaration
            | Kind::MethodDeclaration
            | Kind::MethodSignature
            | Kind::Constructor
            | Kind::GetAccessor
            | Kind::SetAccessor
            | Kind::FunctionExpression
            | Kind::ArrowFunction
    )
}

fn ts_logical(n: P<Node>) -> Option<Kind> {
    if n.kind() != Kind::BinaryExpression {
        return None;
    }
    let op = n.as_binary_expression().operator_token.kind();
    matches!(op, Kind::AmpersandAmpersandToken | Kind::BarBarToken).then_some(op)
}

fn ts_ops(n: P<Node>, out: &mut Vec<&'static str>) {
    if n.kind() == Kind::ParenthesizedExpression {
        for c in children(n) {
            ts_ops(c, out);
        }
    } else if let Some(op) = ts_logical(n) {
        let b = n.as_binary_expression();
        ts_ops(b.left, out);
        out.push(if op == Kind::AmpersandAmpersandToken {
            "&&"
        } else {
            "||"
        });
        ts_ops(b.right(), out);
    }
}

impl<'a> Ts<'_, 'a> {
    /// The symbol a function node is: the node itself, or the declaration it initializes, starts where the symbol does.
    fn symbol_of(&mut self, f: P<Node>) -> Option<(&'a str, P<Node>)> {
        let sf = self.sf;
        let mut nodes = vec![f];
        if let Some(p) = crate::extract::util::parent(f)
            && matches!(
                p.kind(),
                Kind::VariableDeclaration | Kind::PropertyAssignment | Kind::PropertyDeclaration
            )
        {
            nodes.push(p);
        }
        nodes.into_iter().find_map(|n| {
            let s = start(n);
            if !self.lines.contains(&line_of(sf, s)) {
                return None;
            }
            let (l, c) = tsrs_scanner::get_ecma_line_and_utf16_character_of_position(&*sf, s);
            let id = self.w.at.remove(&(l as i64 + 1, c as i64 + 1))?;
            Some((id, n))
        })
    }

    fn visit(&mut self, n: P<Node>, nesting: u32) {
        let chained = std::mem::take(&mut self.w.chained);
        let k = n.kind();
        if is_function(k) {
            if let Some((id, whole)) = self.symbol_of(n) {
                // an abstract or interface method, an overload signature
                if n.body().is_none() {
                    self.w.bodyless += 1;
                    return;
                }
                self.w
                    .has_body(id, start(whole) as usize, end(whole) as usize);
                self.w.stack.push(Metrics::function());
                for c in children(n) {
                    self.visit(c, 0);
                }
                let m = self.w.stack.pop().unwrap();
                self.w.out.insert(id.to_string(), m);
            } else {
                for c in children(n) {
                    self.visit(c, nesting + 1);
                }
            }
            return;
        }
        match k {
            Kind::IfStatement => self.visit_if(n, nesting, false),
            Kind::ConditionalExpression => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                let c = n.as_conditional_expression();
                self.visit(c.condition, nesting);
                self.visit(c.when_true, nesting + 1);
                self.visit(c.when_false, nesting + 1);
            }
            Kind::ForStatement
            | Kind::ForInStatement
            | Kind::ForOfStatement
            | Kind::WhileStatement
            | Kind::DoStatement => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                let body = n.statement();
                for c in children(n) {
                    self.visit(c, nesting + u32::from(c == body));
                }
            }
            Kind::SwitchStatement => {
                self.w.m().structure(nesting, true);
                let s = n.as_switch_statement();
                self.visit(s.expression, nesting);
                self.visit(s.case_block, nesting + 1);
            }
            Kind::CaseClause => {
                self.w.m().cyclomatic += 1;
                for c in children(n) {
                    self.visit(c, nesting);
                }
            }
            Kind::CatchClause => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                for c in children(n) {
                    self.visit(c, nesting + 1);
                }
            }
            Kind::BreakStatement | Kind::ContinueStatement => {
                if n.label().is_some() {
                    self.w.m().cognitive += 1;
                }
            }
            Kind::BinaryExpression => {
                let op = n.as_binary_expression().operator_token.kind();
                if matches!(
                    op,
                    Kind::AmpersandAmpersandToken | Kind::BarBarToken | Kind::QuestionQuestionToken
                ) || tsrs_ast::generated::is_logical_or_coalescing_assignment_operator(op)
                {
                    self.w.m().cyclomatic += 1;
                }
                let logical = ts_logical(n).is_some();
                if logical && !chained {
                    let mut ops = Vec::new();
                    ts_ops(n, &mut ops);
                    self.w.m().cognitive += Walker::runs(&ops);
                }
                for c in children(n) {
                    self.w.chained = logical
                        && matches!(
                            c.kind(),
                            Kind::BinaryExpression | Kind::ParenthesizedExpression
                        );
                    self.visit(c, nesting);
                }
            }
            Kind::ParenthesizedExpression => {
                for c in children(n) {
                    self.w.chained = chained;
                    self.visit(c, nesting);
                }
            }
            _ => {
                for c in children(n) {
                    self.visit(c, nesting);
                }
            }
        }
    }

    fn visit_if(&mut self, n: P<Node>, nesting: u32, else_if: bool) {
        self.w.m().cyclomatic += 1;
        self.w.m().structure(nesting, !else_if);
        let i = n.as_if_statement();
        self.visit(i.expression, nesting);
        self.visit(i.then_statement, nesting + 1);
        match i.else_statement {
            Some(e) if e.kind() == Kind::IfStatement => self.visit_if(e, nesting, true),
            Some(e) => {
                self.w.m().cognitive += 1;
                self.visit(e, nesting + 1);
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests;
