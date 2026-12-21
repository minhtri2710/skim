//! Constant folding on tree-sitter expressions of the statement languages (src/slice/fold-syntax.ts): literals, the
//! variables a lookup knows, arithmetic, comparisons, boolean operators, conditionals and Java's
//! String.charAt/length/equals. A value is the set of values the expression may have (a variable assigned different
//! constants on two paths has both), so a condition is decided only when every combination agrees.

use std::cmp::Ordering;

use super::syntax_lang::{conditionals, is_id, named};
use crate::lang::tree::Node;
use skim_core::js;
use skim_core::re;

#[derive(Clone, Debug)]
pub enum Prim {
    Str(String),
    Num(f64),
    Bool(bool),
}

/// SameValueZero, as Array.prototype.includes compares.
pub fn same_value_zero(a: &Prim, b: &Prim) -> bool {
    match (a, b) {
        (Prim::Str(x), Prim::Str(y)) => x == y,
        (Prim::Num(x), Prim::Num(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Prim::Bool(x), Prim::Bool(y)) => x == y,
        _ => false,
    }
}

/// Possible values, at most MAX_VALUES, deduplicated.
pub type Values = Vec<Prim>;

const MAX_VALUES: usize = 4;

/// A Java escape: \n, \t, ... (a Java char literal is a one-character string).
fn java_escape(s: &str) -> Option<&'static str> {
    Some(match s {
        "n" => "\n",
        "t" => "\t",
        "r" => "\r",
        "b" => "\u{8}",
        "f" => "\u{c}",
        "0" => "\0",
        "\\" => "\\",
        "'" => "'",
        "\"" => "\"",
        _ => return None,
    })
}

fn dedupe(vs: Vec<Prim>) -> Option<Values> {
    let mut out: Vec<Prim> = Vec::new();
    for v in vs {
        if !out.iter().any(|o| same_value_zero(o, &v)) {
            out.push(v);
        }
    }
    (out.len() <= MAX_VALUES).then_some(out)
}

/// The values either of two may have; None when one is unknown or there are too many.
pub fn join_values(a: Option<&Values>, b: Option<&Values>) -> Option<Values> {
    let (a, b) = (a?, b?);
    dedupe(a.iter().chain(b).cloned().collect())
}

/// Truthiness by language: Ruby treats only false (and nil) as false; PHP also "0".
fn truthy(v: &Prim, lang: &str) -> bool {
    if lang == "ruby" {
        return !matches!(v, Prim::Bool(false));
    }
    match v {
        Prim::Str(s) => !s.is_empty() && !(lang == "php" && s == "0"),
        Prim::Num(n) => *n != 0.0,
        Prim::Bool(b) => *b,
    }
}

/// True or false when every possible value of a condition agrees, None otherwise.
pub fn decided(vs: Option<&Values>, lang: &str) -> Option<bool> {
    let vs = vs?;
    let first = truthy(vs.first()?, lang);
    vs.iter().all(|v| truthy(v, lang) == first).then_some(first)
}

fn utf16_len(s: &str) -> usize {
    js::utf16_len(s)
}

fn string_text(lang: &str, n: Node) -> Option<String> {
    // Scala and Dart keep a string's text in the node itself: "a", 'a', """a""", r'a'; escapes and $x are not folded
    if lang == "scala" || lang == "dart" {
        // Scala's literal is a leaf; a Dart literal has child nodes, folded unless one is a ${x} or $x substitution
        let interpolated = if lang == "dart" {
            !n.descendants_of_type(&["template_substitution"]).is_empty()
        } else {
            !named(Some(n)).is_empty()
        };
        if interpolated {
            return None;
        }
        let m = re!(r#"^(r?)("""|'''|"|')([\s\S]*)\2$"#).exec(&n.text())?;
        let (raw, quote, body) = (
            m.get(1).unwrap_or_default(),
            m.get(2).unwrap_or_default(),
            m.get(3).unwrap_or_default(),
        );
        if raw.is_empty() && quote.len() == 1 && body.contains('\\') {
            return None;
        }
        return Some(body);
    }
    let mut out = String::new();
    for c in named(Some(n)) {
        let t = c.kind();
        if re!(r"^(string_fragment|string_content|string_literal_content|interpreted_string_literal_content|raw_string_literal_content|line_str_text|raw_string_content)$").test(t) {
            out.push_str(&c.text());
        } else if t == "str_escaped_char" || t == "escape_sequence" {
            out.push_str(java_escape(&js::slice_utf16(&c.text(), 1, usize::MAX))?);
        } else if t == "string_start" || t == "string_end" {
            // python: no prefix (b, f, r change the value or interpolate)
            if t == "string_start" && !re!(r#"^["']"#).test(&c.text()) {
                return None;
            }
        } else {
            return None;
        }
    }
    if lang == "go" && n.kind() == "raw_string_literal" && named(Some(n)).is_empty() {
        let t = n.text();
        return Some(js::slice_utf16(&t, 1, utf16_len(&t).saturating_sub(1)));
    }
    Some(out)
}

fn finite(v: f64) -> Option<Prim> {
    v.is_finite().then_some(Prim::Num(v))
}

/// The value of a literal node; None when n is no literal skim folds.
fn literal(lang: &str, n: Node) -> Option<Prim> {
    let text = n.text();
    match n.kind() {
        "number_literal" => {
            // C and C++: decimal integers and floats with suffixes
            let t =
                re!(r"([uU]?[lL]{0,2}|[lL]{1,2}[uU])$").replace_first(&text.replace('\'', ""), "");
            if re!(r"^\d+$").test(&t) {
                return Some(Prim::Num(js::to_number(&t)));
            }
            let v = if re!(r"^(\d+\.\d*|\.\d+)([eE][+-]?\d+)?[fFlL]?$").test(&text) {
                js::to_number(&re!(r"[fFlL]$").replace_first(&text, ""))
            } else {
                f64::NAN
            };
            finite(v)
        }
        "decimal_integer_literal" | "int_literal" | "integer_literal" | "integer" => {
            let t = re!(r"([iu](8|16|32|64|128|size)|[uUlL]+)$")
                .replace_first(&text.replace('_', ""), "");
            re!(r"^\d+$").test(&t).then(|| Prim::Num(js::to_number(&t)))
        }
        "decimal_floating_point_literal"
        | "double_literal"
        | "real_literal"
        | "floating_point_literal"
        | "float_literal"
        | "float" => finite(js::to_number(
            &re!(r"[fFdD]$").replace_first(&text.replace('_', ""), ""),
        )),
        "true" => Some(Prim::Bool(true)),
        "false" => Some(Prim::Bool(false)),
        "boolean_literal" | "boolean" => {
            if re!(r"^true$", "i").test(&text) {
                Some(Prim::Bool(true))
            } else if re!(r"^false$", "i").test(&text) {
                Some(Prim::Bool(false))
            } else {
                None
            }
        }
        "verbatim_string_literal" => Some(Prim::Str(
            js::slice_utf16(&text, 2, utf16_len(&text).saturating_sub(1)).replace("\"\"", "\""),
        )),
        "character_literal" => {
            let body = js::slice_utf16(&text, 1, utf16_len(&text).saturating_sub(1));
            if utf16_len(&body) == 1 {
                return Some(Prim::Str(body));
            }
            if let Some(escaped) = body.strip_prefix('\\') {
                java_escape(escaped).map(|e| Prim::Str(e.to_string()))
            } else {
                None
            }
        }
        "line_string_literal"
        | "string_literal"
        | "string"
        | "encapsed_string"
        | "interpreted_string_literal"
        | "raw_string_literal" => string_text(lang, n).map(Prim::Str),
        _ => None,
    }
}

fn is_int(v: &Prim) -> bool {
    matches!(v, Prim::Num(n) if n.is_finite() && n.fract() == 0.0)
}

fn to_string(v: &Prim) -> String {
    match v {
        Prim::Str(s) => s.clone(),
        Prim::Num(n) => js::number_to_string(*n),
        Prim::Bool(b) => b.to_string(),
    }
}

/// String comparison by UTF-16 code units (numbers compare apart); Java compares no strings with < or >.
fn compare(lang: &str, a: &Prim, b: &Prim) -> Option<Ordering> {
    match (a, b) {
        (Prim::Str(x), Prim::Str(y)) if lang != "java" => Some(js::cmp_utf16(x, y)),
        _ => None,
    }
}

fn same_type(a: &Prim, b: &Prim) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

fn strict_eq(a: &Prim, b: &Prim) -> bool {
    match (a, b) {
        (Prim::Str(x), Prim::Str(y)) => x == y,
        (Prim::Num(x), Prim::Num(y)) => x == y,
        (Prim::Bool(x), Prim::Bool(y)) => x == y,
        _ => false,
    }
}

fn binary(lang: &str, op: &str, a: &Prim, b: &Prim) -> Option<Prim> {
    let nums = match (a, b) {
        (Prim::Num(x), Prim::Num(y)) => Some((*x, *y)),
        _ => None,
    };
    let relational = |f: fn(f64, f64) -> bool, g: fn(Ordering) -> bool| -> Option<Prim> {
        if let Some((x, y)) = nums {
            return Some(Prim::Bool(f(x, y)));
        }
        compare(lang, a, b).map(|o| Prim::Bool(g(o)))
    };
    match op {
        "+" => {
            if let Some((x, y)) = nums {
                return Some(Prim::Num(x + y));
            }
            if let (Prim::Str(x), Prim::Str(y)) = (a, b) {
                return Some(Prim::Str(format!("{x}{y}")));
            }
            // Java, Kotlin and C# build strings with + from any value; Python, Ruby and Go reject str + int; a Java char + int is arithmetic
            if matches!(lang, "java" | "kotlin" | "csharp")
                && (matches!(a, Prim::Str(_)) || matches!(b, Prim::Str(_)))
            {
                let (other, s) = if let Prim::Str(s) = a {
                    (b, s)
                } else if let Prim::Str(s) = b {
                    (a, s)
                } else {
                    unreachable!()
                };
                if matches!(other, Prim::Num(_)) && utf16_len(s) == 1 && lang == "java" {
                    return None;
                }
                return Some(Prim::Str(format!("{}{}", to_string(a), to_string(b))));
            }
            None
        }
        "." => {
            // PHP concatenation: strings and integers
            if lang != "php" {
                return None;
            }
            let text = |x: &Prim| match x {
                Prim::Str(s) => Some(s.clone()),
                x if is_int(x) => Some(to_string(x)),
                _ => None,
            };
            Some(Prim::Str(format!("{}{}", text(a)?, text(b)?)))
        }
        "-" => nums.map(|(x, y)| Prim::Num(x - y)),
        "*" => nums.map(|(x, y)| Prim::Num(x * y)),
        "/" => {
            let (x, y) = nums?;
            if y == 0.0 {
                return None;
            }
            if lang == "python" || lang == "php" || !is_int(a) || !is_int(b) {
                return Some(Prim::Num(x / y));
            }
            Some(Prim::Num(if lang == "ruby" {
                (x / y).floor()
            } else {
                (x / y).trunc()
            }))
        }
        "//" => nums
            .filter(|(_, y)| *y != 0.0)
            .map(|(x, y)| Prim::Num((x / y).floor())),
        "%" => {
            let (x, y) = nums?;
            if y == 0.0 {
                return None;
            }
            Some(Prim::Num(if lang == "python" || lang == "ruby" {
                ((x % y) + y) % y
            } else {
                x % y
            }))
        }
        "<" => relational(|x, y| x < y, |o| o == Ordering::Less),
        "<=" => relational(|x, y| x <= y, |o| o != Ordering::Greater),
        ">" => relational(|x, y| x > y, |o| o == Ordering::Greater),
        ">=" => relational(|x, y| x >= y, |o| o != Ordering::Less),
        "===" | "!==" => Some(Prim::Bool(if same_type(a, b) {
            (op == "===") == strict_eq(a, b)
        } else {
            op == "!=="
        })),
        "==" | "!=" => {
            // Java == compares String references, not their text
            if !same_type(a, b) {
                return None;
            }
            if let (Prim::Str(x), Prim::Str(y)) = (a, b)
                && lang == "java"
                && (utf16_len(x) != 1 || utf16_len(y) != 1)
            {
                return None;
            }
            Some(Prim::Bool((op == "==") == strict_eq(a, b)))
        }
        _ => None,
    }
}

fn product(a: &Values, b: &Values, f: impl Fn(&Prim, &Prim) -> Option<Prim>) -> Option<Values> {
    let mut out = Vec::new();
    for x in a {
        for y in b {
            out.push(f(x, y)?);
        }
    }
    dedupe(out)
}

fn map(a: &Values, f: impl Fn(&Prim) -> Option<Prim>) -> Option<Values> {
    let mut out = Vec::new();
    for x in a {
        out.push(f(x)?);
    }
    dedupe(out)
}

/// The first anonymous child's type (the operator token of nodes without an operator field).
fn token(n: Node) -> String {
    match n.field("operator") {
        Some(o) => o.text(),
        None => n
            .children()
            .into_iter()
            .find(|c| !c.is_named())
            .map(|c| c.kind().to_string())
            .unwrap_or_default(),
    }
}

/// The possible values of an expression, or None when it is not constant.
pub fn fold<'t>(
    lang: &str,
    n: Option<Node<'t>>,
    lookup: &dyn Fn(Node<'t>) -> Option<Values>,
) -> Option<Values> {
    let n = n?;
    if let Some(lit) = literal(lang, n) {
        return Some(vec![lit]);
    }
    let f = |x: Option<Node<'t>>| fold(lang, x, lookup);
    if is_id(lang, Some(n)) {
        return lookup(n);
    }
    match n.kind() {
        "parenthesized_expression" => {
            let inner = named(Some(n));
            if inner.len() == 1 {
                f(Some(inner[0]))
            } else {
                None
            }
        }
        "unary_expression"
        | "unary_operator"
        | "not_operator"
        | "prefix_unary_expression"
        | "prefix_expression"
        | "unary_op_expression"
        | "unary" => {
            let operand = n
                .field("operand")
                .or_else(|| n.field("argument"))
                .or_else(|| named(Some(n)).first().copied());
            let t = token(n);
            let op = if n.kind() == "not_operator" || t == "not" {
                "!".to_string()
            } else {
                t
            };
            let v = f(operand)?;
            match op.as_str() {
                "!" => map(&v, |x| Some(Prim::Bool(!truthy(x, lang)))),
                "-" => map(&v, |x| {
                    if let Prim::Num(n) = x {
                        Some(Prim::Num(-n))
                    } else {
                        None
                    }
                }),
                "+" => map(&v, |x| {
                    if let Prim::Num(n) = x {
                        Some(Prim::Num(*n))
                    } else {
                        None
                    }
                }),
                _ => None,
            }
        }
        "binary_expression"
        | "binary_operator"
        | "boolean_operator"
        | "binary"
        | "equality_expression"
        | "comparison_expression"
        | "conjunction_expression"
        | "disjunction_expression"
        | "additive_expression"
        | "multiplicative_expression" => {
            // Kotlin's operands and operator have no fields
            let (l, r) = if n.field("left").is_some() {
                (n.field("left"), n.field("right"))
            } else {
                let k = named(Some(n));
                (k.first().copied(), k.get(1).copied())
            };
            let op = token(n);
            let left = f(l);
            // Python and Ruby and/or yield an operand, the other languages a boolean
            let operand = lang == "python" || lang == "ruby";
            if matches!(op.as_str(), "&&" | "||" | "and" | "or") {
                let d = decided(left.as_ref(), lang);
                let and = op == "&&" || op == "and";
                // short circuit: false && x, true || x
                if let Some(d) = d.filter(|d| *d != and) {
                    return if operand {
                        left
                    } else {
                        Some(vec![Prim::Bool(d)])
                    };
                }
                let right = f(r);
                if d.is_none() {
                    let rd = decided(right.as_ref(), lang);
                    // x && false, x || true (the operands have no side effects that matter here)
                    return match rd {
                        Some(rd) if !operand && rd != and => Some(vec![Prim::Bool(rd)]),
                        _ => None,
                    };
                }
                return if operand {
                    right
                } else {
                    map(&right?, |x| Some(Prim::Bool(truthy(x, lang))))
                };
            }
            let right = f(r);
            product(&left?, &right?, |a, b| binary(lang, &op, a, b))
        }
        "comparison_operator" => {
            let operands = named(Some(n));
            let ops = n.fields("operators");
            if operands.len() != 2 || ops.len() != 1 {
                return None;
            }
            let op = if ops[0].text() == "<>" {
                "!=".to_string()
            } else {
                ops[0].text()
            };
            let a = f(Some(operands[0]))?;
            let b = f(Some(operands[1]))?;
            product(&a, &b, |x, y| binary(lang, &op, x, y))
        }
        "method_invocation" => {
            // String methods on a constant receiver
            let recv = f(n.field("object"))?;
            if recv.iter().any(|r| !matches!(r, Prim::Str(_))) {
                return None;
            }
            let name = n.field("name").map(|x| x.text());
            let args: Vec<Values> = named(n.field("arguments"))
                .into_iter()
                .map(|a| f(Some(a)))
                .collect::<Option<_>>()?;
            let s = |p: &Prim| {
                if let Prim::Str(s) = p {
                    s.clone()
                } else {
                    unreachable!()
                }
            };
            match (name.as_deref(), args.len()) {
                (Some("length"), 0) => map(&recv, |x| Some(Prim::Num(utf16_len(&s(x)) as f64))),
                (Some("charAt"), 1) => product(&recv, &args[0], |x, i| {
                    let text = s(x);
                    match i {
                        Prim::Num(i)
                            if is_int(&Prim::Num(*i))
                                && *i >= 0.0
                                && (*i as usize) < utf16_len(&text) =>
                        {
                            Some(Prim::Str(js::slice_utf16(
                                &text,
                                *i as usize,
                                *i as usize + 1,
                            )))
                        }
                        _ => None,
                    }
                }),
                (Some("equals"), 1) => product(&recv, &args[0], |x, o| {
                    Some(Prim::Bool(matches!(o, Prim::Str(o) if *o == s(x))))
                }),
                _ => None,
            }
        }
        _ => {
            let (condition, branches) = conditionals(lang, n)?;
            let (yes, no) = (branches.first().copied()?, branches.get(1).copied()?);
            match decided(f(condition).as_ref(), lang) {
                Some(d) => f(Some(if d { yes } else { no })),
                None => join_values(f(Some(yes)).as_ref(), f(Some(no)).as_ref()),
            }
        }
    }
}
