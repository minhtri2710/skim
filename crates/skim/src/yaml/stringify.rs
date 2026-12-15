//! yaml 2.9.1 stringify/* in flow context: what addPairToJSMap's stringifyKey needs for collection-valued keys.

use std::collections::HashSet;

use super::compose::sval_display;
use super::node::*;
use super::tags::{self, ScalarTag, Tag};
use crate::js;

const LINE_WIDTH: usize = 80;
const MIN_CONTENT_WIDTH: usize = 20;
const DQ_MIN_MULTI_LINE: usize = 40;

#[derive(Clone)]
struct SCtx {
    indent: String,
    indent_step: String,
    in_flow: Option<bool>,
    implicit_key: bool,
    all_null_values: bool,
    indent_at_start: Option<usize>,
}

struct St<'d> {
    doc: &'d Document,
    anchors: HashSet<String>,
    /// schema.tags with the document's pushed known tags.
    tags: Vec<tags::TagEntry>,
}

type R = Result<String, String>;

/// key.toString(strCtx) for a collection-valued (or alias) key: strCtx is inFlow with the anchors resolved so far.
pub fn stringify_key_node(doc: &Document, key: &Node, anchors: Vec<String>) -> R {
    let mut tags = tags::schema_tags(doc.schema);
    for t in &doc.pushed_tags {
        if let Some(k) = tags::known_tag(SchemaName::Core, t) {
            tags.push(tags::TagEntry {
                tag: k,
                default: tags::Default::No,
                has_test: false,
            });
        }
    }
    let mut st = St {
        doc,
        anchors: anchors.into_iter().collect(),
        tags,
    };
    let mut ctx = SCtx {
        indent: String::new(),
        indent_step: "  ".into(),
        in_flow: Some(true),
        implicit_key: false,
        all_null_values: false,
        indent_at_start: None,
    };
    node_to_string(&mut st, key, &mut ctx, &mut None)
}

/// Node.toString(ctx): collections stringify their items, aliases print *name, scalars String(value).
fn node_to_string(
    st: &mut St,
    node: &Node,
    ctx: &mut SCtx,
    on_comment: &mut Option<&mut bool>,
) -> R {
    match &node.kind {
        Kind::Alias(src) => alias_to_string(st, src, ctx),
        Kind::Scalar(s) => Ok(sval_display(&s.value)),
        Kind::Map { items, class, .. } => {
            let mut c = ctx.clone();
            if *class == MapClass::Set {
                if !items.iter().all(|p| null_like(p.value.as_ref(), true)) {
                    return Err("Set items must all have null values".into());
                }
                c.all_null_values = true;
            } else if !c.all_null_values && items.iter().all(|p| p.value.is_none()) {
                c.all_null_values = true;
            }
            let entries: Vec<Entry> = items.iter().map(Entry::Pair).collect();
            let item_indent = c.indent.clone();
            flow_collection(
                st,
                node,
                &entries,
                &mut c,
                ('{', '}'),
                item_indent,
                on_comment,
            )
        }
        Kind::Seq { items, .. } => {
            let entries: Vec<Entry> = items
                .iter()
                .map(|it| match it {
                    Item::Node(n) => Entry::Node(n),
                    Item::Pair(p) => Entry::Pair(p),
                })
                .collect();
            let item_indent = format!("{}  ", ctx.indent);
            let mut c = ctx.clone();
            flow_collection(
                st,
                node,
                &entries,
                &mut c,
                ('[', ']'),
                item_indent,
                on_comment,
            )
        }
    }
}

fn null_like(v: Option<&Node>, allow_scalar: bool) -> bool {
    match v {
        None => true,
        Some(n) => {
            allow_scalar
                && matches!(&n.kind, Kind::Scalar(s) if s.value == SVal::Null)
                && n.comment_before.as_deref().is_none_or(str::is_empty)
                && n.comment.as_deref().is_none_or(str::is_empty)
                && n.tag.as_deref().is_none_or(str::is_empty)
        }
    }
}

fn alias_to_string(st: &St, src: &str, ctx: &SCtx) -> R {
    anchor_is_valid(src)?;
    if !st.anchors.contains(src) {
        return Err(format!(
            "Unresolved alias (the anchor must be set before the alias): {src}"
        ));
    }
    Ok(if ctx.implicit_key {
        format!("*{src} ")
    } else {
        format!("*{src}")
    })
}

fn anchor_is_valid(a: &str) -> Result<(), String> {
    if a.chars().any(|c| {
        (c as u32) <= 0x19 || js::is_js_whitespace(c) || matches!(c, ',' | '[' | ']' | '{' | '}')
    }) {
        return Err(format!(
            "Anchor must not contain whitespace or control characters: {}",
            js::quote(a)
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Entry<'a> {
    Node(&'a Node),
    Pair(&'a Pair),
}

/// str.replace(/^(?!$)(?: $)?/gm, '#'): every non-empty line gets '#', a line of one space becomes '#'.
fn comment_string(s: &str) -> String {
    s.split('\n')
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else if l == " " {
                "#".into()
            } else {
                format!("#{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn indent_comment(comment: &str, indent: &str) -> String {
    if !comment.is_empty() && comment.chars().all(|c| c == '\n') {
        return comment[1..].to_string();
    }
    if indent.is_empty() {
        return comment.to_string();
    }
    comment
        .split('\n')
        .map(|l| {
            if l.chars().all(|c| c == ' ') {
                l.to_string()
            } else {
                format!("{indent}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn line_comment(s: &str, indent: &str, comment: &str) -> String {
    if s.ends_with('\n') {
        indent_comment(comment, indent)
    } else if comment.contains('\n') {
        format!("\n{}", indent_comment(comment, indent))
    } else {
        format!("{}{comment}", if s.ends_with(' ') { "" } else { " " })
    }
}

fn add_comment_before(ctx: &SCtx, lines: &mut Vec<String>, comment: Option<&str>) {
    if let Some(c) = comment.filter(|c| !c.is_empty()) {
        let ic = indent_comment(&comment_string(c), &ctx.indent);
        lines.push(ic.trim_start_matches(js::is_js_whitespace).to_string());
    }
}

fn flow_collection(
    st: &mut St,
    _node: &Node,
    items: &[Entry],
    ctx: &mut SCtx,
    chars: (char, char),
    item_indent: String,
    _on_comment: &mut Option<&mut bool>,
) -> R {
    let indent = ctx.indent.clone();
    let indent_step = ctx.indent_step.clone();
    let item_indent = format!("{item_indent}{indent_step}");
    let mut item_ctx = SCtx {
        indent: item_indent.clone(),
        in_flow: Some(true),
        ..ctx.clone()
    };
    let mut req_newline = false;
    let mut lines_at_value = 0;
    let mut lines: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut comment: Option<String> = None;
        match item {
            Entry::Node(n) => {
                if n.space_before {
                    lines.push(String::new());
                }
                add_comment_before(ctx, &mut lines, n.comment_before.as_deref());
                if let Some(c) = n.comment.as_ref().filter(|c| !c.is_empty()) {
                    comment = Some(c.clone());
                }
            }
            Entry::Pair(p) => {
                if let Some(k) = &p.key {
                    if k.space_before {
                        lines.push(String::new());
                    }
                    add_comment_before(ctx, &mut lines, k.comment_before.as_deref());
                    if k.comment.as_deref().is_some_and(|c| !c.is_empty()) {
                        req_newline = true;
                    }
                }
                if let Some(v) = &p.value {
                    if let Some(c) = v.comment.as_ref().filter(|c| !c.is_empty()) {
                        comment = Some(c.clone());
                    }
                    if v.comment_before.as_deref().is_some_and(|c| !c.is_empty()) {
                        req_newline = true;
                    }
                } else if let Some(c) = p
                    .key
                    .as_ref()
                    .and_then(|k| k.comment.clone())
                    .filter(|c| !c.is_empty())
                {
                    comment = Some(c);
                }
            }
        }
        if comment.is_some() {
            req_newline = true;
        }
        let mut done = false;
        let mut s = match item {
            Entry::Node(n) => stringify(st, n, &mut item_ctx, &mut Some(&mut done))?,
            Entry::Pair(p) => stringify_pair(st, p, &mut item_ctx, &mut Some(&mut done))?,
        };
        if done {
            comment = None;
        }
        req_newline = req_newline || lines.len() > lines_at_value || s.contains('\n');
        if i + 1 < items.len() {
            s.push(',');
        }
        if let Some(c) = &comment {
            let lc = line_comment(&s, &item_indent, &comment_string(c));
            s.push_str(&lc);
        }
        lines.push(s);
        lines_at_value = lines.len();
    }
    let (start, end) = chars;
    if lines.is_empty() {
        return Ok(format!("{start}{end}"));
    }
    if !req_newline {
        let len: usize = lines.iter().map(|l| js::utf16_len(l) + 2).sum::<usize>() + 2;
        req_newline = len > LINE_WIDTH;
    }
    if req_newline {
        let mut s = start.to_string();
        for line in &lines {
            if line.is_empty() {
                s.push('\n');
            } else {
                s.push_str(&format!("\n{indent_step}{indent}{line}"));
            }
        }
        Ok(format!("{s}\n{indent}{end}"))
    } else {
        Ok(format!("{start} {} {end}", lines.join(" ")))
    }
}

/// The tag a scalar or collection stringifies with (getTagObject).
#[derive(Clone)]
enum TagObj {
    Scalar(ScalarTag, bool),
    Coll(bool, String),
}

fn get_tag_object(st: &St, node: &Node) -> Result<TagObj, String> {
    if let Some(t) = &node.tag {
        let matches: Vec<&tags::TagEntry> = st.tags.iter().filter(|e| e.tag.name() == *t).collect();
        if !matches.is_empty() {
            let fmt = node.scalar().and_then(|s| s.format);
            let e = matches
                .iter()
                .find(|e| match e.tag {
                    Tag::Scalar(s) => s.format() == fmt,
                    Tag::Coll(_) => fmt.is_none(),
                })
                .unwrap_or(&matches[0]);
            return Ok(match e.tag {
                Tag::Scalar(s) => TagObj::Scalar(s, e.default == tags::Default::Yes),
                Tag::Coll(c) => TagObj::Coll(e.default == tags::Default::Yes, c.name()),
            });
        }
    }
    match &node.kind {
        Kind::Scalar(s) => {
            let mut m: Vec<&tags::TagEntry> = st
                .tags
                .iter()
                .filter(|e| matches!(e.tag, Tag::Scalar(t) if identify(t, &s.value)))
                .collect();
            if m.len() > 1 {
                let tm: Vec<&tags::TagEntry> = m.iter().copied().filter(|e| e.has_test).collect();
                if !tm.is_empty() {
                    m = tm;
                }
            }
            let fmt = s.format;
            let pick = m
                .iter()
                .find(|e| matches!(e.tag, Tag::Scalar(t) if t.format() == fmt))
                .or_else(|| {
                    m.iter()
                        .find(|e| matches!(e.tag, Tag::Scalar(t) if t.format().is_none()))
                });
            match pick {
                Some(e) => {
                    let Tag::Scalar(t) = e.tag else {
                        unreachable!()
                    };
                    Ok(TagObj::Scalar(t, e.default == tags::Default::Yes))
                }
                None => {
                    let name = match &s.value {
                        SVal::Null => "null",
                        SVal::Bool(_) => "Boolean",
                        SVal::Num(_) => "Number",
                        SVal::Str(_) => "String",
                        SVal::Bytes(_) => "Buffer",
                        SVal::Date(_) => "Date",
                        SVal::Merge => "Symbol",
                    };
                    Err(format!("Tag not resolved for {name} value"))
                }
            }
        }
        Kind::Map { .. } => Ok(TagObj::Coll(true, tags::CollTag::Map.name())),
        Kind::Seq { .. } => Ok(TagObj::Coll(true, tags::CollTag::Seq.name())),
        Kind::Alias(_) => unreachable!(),
    }
}

fn identify(t: ScalarTag, v: &SVal) -> bool {
    let int = |n: f64| n.is_finite() && n.fract() == 0.0;
    match (t, v) {
        (ScalarTag::Str, SVal::Str(_)) => true,
        (ScalarTag::Null, SVal::Null) => true,
        (ScalarTag::Bool, SVal::Bool(_)) => true,
        (ScalarTag::True11, SVal::Bool(b)) => *b,
        (ScalarTag::False11, SVal::Bool(b)) => !*b,
        (
            ScalarTag::Int
            | ScalarTag::IntBin11
            | ScalarTag::IntOct11
            | ScalarTag::Int11
            | ScalarTag::IntHex11
            | ScalarTag::IntTime,
            SVal::Num(n),
        ) => int(*n),
        (ScalarTag::IntOct | ScalarTag::IntHex, SVal::Num(n)) => int(*n) && *n >= 0.0,
        (
            ScalarTag::FloatNaN
            | ScalarTag::FloatExp
            | ScalarTag::Float
            | ScalarTag::FloatExp11
            | ScalarTag::Float11
            | ScalarTag::FloatTime,
            SVal::Num(_),
        ) => true,
        (ScalarTag::Binary, SVal::Bytes(_)) => true,
        (ScalarTag::Timestamp, SVal::Date(_)) => true,
        (ScalarTag::Merge, SVal::Merge) => true,
        (ScalarTag::Merge, SVal::Str(s)) => s == "<<",
        _ => false,
    }
}

fn tag_string(doc: &Document, tag: &str) -> String {
    for (handle, prefix) in &doc.tag_handles {
        if let Some(rest) = tag.strip_prefix(prefix.as_str()) {
            let esc: String = rest
                .chars()
                .map(|c| match c {
                    '!' => "%21".into(),
                    ',' => "%2C".into(),
                    '[' => "%5B".into(),
                    ']' => "%5D".into(),
                    '{' => "%7B".into(),
                    '}' => "%7D".into(),
                    c => c.to_string(),
                })
                .collect();
            return format!("{handle}{esc}");
        }
    }
    if tag.starts_with('!') {
        tag.to_string()
    } else {
        format!("!<{tag}>")
    }
}

/// stringify(item, ctx, onComment)
fn stringify(st: &mut St, node: &Node, ctx: &mut SCtx, on_comment: &mut Option<&mut bool>) -> R {
    if let Kind::Alias(src) = &node.kind {
        return alias_to_string(st, src, ctx);
    }
    let tag_obj = get_tag_object(st, node)?;
    let mut props: Vec<String> = Vec::new();
    if let Some(a) = node.anchor.as_ref().filter(|a| !a.is_empty()) {
        anchor_is_valid(a)?;
        st.anchors.insert(a.clone());
        props.push(format!("&{a}"));
    }
    let default = match &tag_obj {
        TagObj::Scalar(_, d) | TagObj::Coll(d, _) => *d,
    };
    let tag = node.tag.clone().or_else(|| {
        if default {
            None
        } else {
            Some(match &tag_obj {
                TagObj::Scalar(t, _) => t.name(),
                TagObj::Coll(_, n) => n.clone(),
            })
        }
    });
    if let Some(t) = tag {
        props.push(tag_string(st.doc, &t));
    }
    let props = props.join(" ");
    if !props.is_empty() {
        ctx.indent_at_start = Some(ctx.indent_at_start.unwrap_or(0) + js::utf16_len(&props) + 1);
    }
    let s = match (&node.kind, tag_obj) {
        (Kind::Scalar(sc), TagObj::Scalar(t, _)) => stringify_scalar(st, sc, t, ctx)?,
        _ => node_to_string(st, node, ctx, on_comment)?,
    };
    if props.is_empty() {
        return Ok(s);
    }
    Ok(
        if node.scalar().is_some() || s.starts_with('{') || s.starts_with('[') {
            format!("{props} {s}")
        } else {
            format!("{props}\n{}{s}", ctx.indent)
        },
    )
}

fn stringify_scalar(st: &mut St, sc: &Scalar, t: ScalarTag, ctx: &mut SCtx) -> R {
    let v = &sc.value;
    let num = || match v {
        SVal::Num(n) => *n,
        _ => f64::NAN,
    };
    Ok(match t {
        ScalarTag::Str => stringify_string(st, sc, &sval_display(v), sc.ty, ctx, true),
        ScalarTag::Null => {
            if ScalarTag::Null.test(&sc.source) {
                sc.source.clone()
            } else {
                "null".into()
            }
        }
        ScalarTag::Bool => {
            let b = matches!(v, SVal::Bool(true));
            if !sc.source.is_empty()
                && ScalarTag::Bool.test(&sc.source)
                && sc.source.starts_with(['t', 'T']) == b
            {
                sc.source.clone()
            } else {
                b.to_string()
            }
        }
        ScalarTag::True11 | ScalarTag::False11 => {
            let b = matches!(v, SVal::Bool(true));
            let obj = if b {
                ScalarTag::True11
            } else {
                ScalarTag::False11
            };
            if !sc.source.is_empty() && obj.test(&sc.source) {
                sc.source.clone()
            } else {
                b.to_string()
            }
        }
        ScalarTag::IntOct => int_stringify_core(sc, 8, "0o"),
        ScalarTag::IntHex => int_stringify_core(sc, 16, "0x"),
        ScalarTag::IntBin11 => int_stringify_11(sc, 2, "0b"),
        ScalarTag::IntOct11 => int_stringify_11(sc, 8, "0"),
        ScalarTag::IntHex11 => int_stringify_11(sc, 16, "0x"),
        ScalarTag::FloatExp | ScalarTag::FloatExp11 => {
            let n = num();
            if n.is_finite() {
                to_exponential(n)
            } else {
                stringify_number(sc, Some(t))
            }
        }
        ScalarTag::Int
        | ScalarTag::Int11
        | ScalarTag::FloatNaN
        | ScalarTag::Float
        | ScalarTag::Float11 => stringify_number(sc, Some(t)),
        ScalarTag::IntTime | ScalarTag::FloatTime => stringify_sexagesimal(sc),
        ScalarTag::Merge => "<<".into(),
        ScalarTag::Timestamp => match v {
            SVal::Date(d) if d.is_nan() => return Err("Invalid Date".into()),
            SVal::Date(d) => {
                let iso = js::iso_date(*d);

                iso.strip_suffix(".000Z")
                    .map(|s| s.strip_suffix("T00:00:00").unwrap_or(s).to_string())
                    .unwrap_or(iso)
            }
            _ => String::new(),
        },
        ScalarTag::Binary => {
            let SVal::Bytes(b) = v else {
                return Ok(String::new());
            };
            let s = base64_encode(b);
            let ty = sc.ty.unwrap_or(ScalarType::BlockLiteral);
            let s = if ty != ScalarType::QuoteDouble {
                let lw = (LINE_WIDTH as isize - ctx.indent.len() as isize)
                    .max(MIN_CONTENT_WIDTH as isize) as usize;
                let lines: Vec<String> = s
                    .as_bytes()
                    .chunks(lw)
                    .map(|c| String::from_utf8_lossy(c).into_owned())
                    .collect();
                lines.join(if ty == ScalarType::BlockLiteral {
                    "\n"
                } else {
                    " "
                })
            } else {
                s
            };
            let fake = Scalar {
                value: SVal::Str(s.clone()),
                ty: Some(ty),
                source: String::new(),
                format: None,
                min_fraction_digits: None,
            };
            stringify_string(st, &fake, &s, Some(ty), ctx, false)
        }
    })
}

fn base64_encode(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn stringify_number(sc: &Scalar, tag: Option<ScalarTag>) -> String {
    let SVal::Num(n) = sc.value else {
        return sval_display(&sc.value);
    };
    if !n.is_finite() {
        return if n.is_nan() {
            ".nan".into()
        } else if n < 0.0 {
            "-.inf".into()
        } else {
            ".inf".into()
        };
    }
    let mut s = if n == 0.0 && n.is_sign_negative() {
        "-0".to_string()
    } else {
        js::number_to_string(n)
    };
    let tag_is_float = tag.is_none_or(|t| t.name() == "tag:yaml.org,2002:float");
    let tag_ok = sc.min_fraction_digits.is_some()
        && sc.format.is_none()
        && tag_is_float
        && (s.starts_with(|c: char| c.is_ascii_digit())
            || s.strip_prefix('-')
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit())))
        && !s.contains('e');
    if tag_ok {
        let mfd = sc.min_fraction_digits.unwrap();
        let i = match s.find('.') {
            Some(i) => i,
            None => {
                s.push('.');
                s.len() - 1
            }
        };
        let have = s.len() - i - 1;
        for _ in have..mfd {
            s.push('0');
        }
    }
    s
}

fn int_stringify_core(sc: &Scalar, radix: u32, prefix: &str) -> String {
    match sc.value {
        SVal::Num(n) if n.is_finite() && n.fract() == 0.0 && n >= 0.0 => {
            format!("{prefix}{}", int_to_radix(n, radix))
        }
        _ => stringify_number(sc, None),
    }
}

fn int_stringify_11(sc: &Scalar, radix: u32, prefix: &str) -> String {
    match sc.value {
        SVal::Num(n) if n.is_finite() && n.fract() == 0.0 => {
            let s = int_to_radix(n, radix);
            if n < 0.0 {
                format!("-{prefix}{}", &s[1..])
            } else {
                format!("{prefix}{s}")
            }
        }
        _ => stringify_number(sc, None),
    }
}

/// Number.prototype.toString(radix) for an integral double (exact digits).
pub fn int_to_radix(n: f64, radix: u32) -> String {
    if n == 0.0 {
        return "0".into();
    }
    let neg = n < 0.0;
    let a = n.abs();
    let bits = a.to_bits();
    let exp = ((bits >> 52) & 0x7FF) as i32 - 1075;
    let mant = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let mut limbs: Vec<u32> = vec![mant as u32, (mant >> 32) as u32];
    if exp >= 0 {
        for _ in 0..exp {
            let mut carry = 0u32;
            for l in limbs.iter_mut() {
                let v = ((*l as u64) << 1) | carry as u64;
                *l = v as u32;
                carry = (v >> 32) as u32;
            }
            if carry != 0 {
                limbs.push(carry);
            }
        }
    } else {
        let v = mant >> (-exp);
        limbs = vec![v as u32, (v >> 32) as u32];
    }
    let mut digits = Vec::new();
    while limbs.iter().any(|&l| l != 0) {
        let mut rem = 0u64;
        for l in limbs.iter_mut().rev() {
            let cur = (rem << 32) | *l as u64;
            *l = (cur / radix as u64) as u32;
            rem = cur % radix as u64;
        }
        digits.push(std::char::from_digit(rem as u32, radix).unwrap());
    }
    let s: String = digits.into_iter().rev().collect();
    if neg { format!("-{s}") } else { s }
}

/// Number.prototype.toExponential() with no argument.
pub fn to_exponential(n: f64) -> String {
    let s = format!("{n:e}");
    let (m, e) = s.split_once('e').unwrap();
    if e.starts_with('-') {
        format!("{m}e{e}")
    } else {
        format!("{m}e+{e}")
    }
}

fn stringify_sexagesimal(sc: &Scalar) -> String {
    let SVal::Num(mut value) = sc.value else {
        return sval_display(&sc.value);
    };
    if value.is_nan() || !value.is_finite() {
        return stringify_number(sc, None);
    }
    let mut sign = "";
    if value < 0.0 {
        sign = "-";
        value *= -1.0;
    }
    let mut parts = vec![value % 60.0];
    if value < 60.0 {
        parts.insert(0, 0.0);
    } else {
        value = (value - parts[0]) / 60.0;
        parts.insert(0, value % 60.0);
        if value >= 60.0 {
            value = (value - parts[0]) / 60.0;
            parts.insert(0, value);
        }
    }
    let joined = parts
        .iter()
        .map(|n| {
            let s = js::number_to_string(*n);
            if js::utf16_len(&s) < 2 {
                format!("{}{s}", "0".repeat(2 - js::utf16_len(&s)))
            } else {
                s
            }
        })
        .collect::<Vec<_>>()
        .join(":");
    // .replace(/000000\d*$/, '')
    let trimmed = match joined.find("000000") {
        Some(_) => {
            let b = joined.as_bytes();
            let mut cut = joined.len();
            for (i, _) in joined.match_indices("000000") {
                if b[i + 6..].iter().all(u8::is_ascii_digit) {
                    cut = i;
                    break;
                }
            }
            joined[..cut].to_string()
        }
        None => joined,
    };
    format!("{sign}{trimmed}")
}

fn stringify_pair(st: &mut St, p: &Pair, ctx: &mut SCtx, on_comment: &mut Option<&mut bool>) -> R {
    let key = p.key.as_ref();
    let value = p.value.as_ref();
    let all_null = ctx.all_null_values;
    let indent = ctx.indent.clone();
    let mut key_comment = key
        .and_then(|k| k.comment.clone())
        .filter(|c| !c.is_empty());
    let explicit_key = key.is_none()
        || (key_comment.is_some() && value.is_none() && ctx.in_flow != Some(true))
        || key.is_some_and(Node::is_collection)
        || key.and_then(|k| k.scalar()).is_some_and(|s| {
            matches!(
                s.ty,
                Some(ScalarType::BlockFolded | ScalarType::BlockLiteral)
            )
        });
    let mut kctx = SCtx {
        all_null_values: false,
        implicit_key: !explicit_key && !all_null,
        indent: format!("{indent}{}", ctx.indent_step),
        ..ctx.clone()
    };
    let mut key_comment_done = false;
    let mut s = match key {
        Some(k) => stringify(st, k, &mut kctx, &mut Some(&mut key_comment_done))?,
        None => stringify_null_value(&kctx),
    };
    if kctx.in_flow == Some(true) && (all_null || value.is_none()) {
        if key_comment_done && let Some(oc) = on_comment.as_mut() {
            **oc = true;
        }
        return Ok(if s.is_empty() {
            "?".into()
        } else if explicit_key {
            format!("? {s}")
        } else {
            s
        });
    }
    if key_comment_done {
        key_comment = None;
    }
    if explicit_key {
        if let Some(kc) = &key_comment {
            let lc = line_comment(&s, &kctx.indent, &comment_string(kc));
            s.push_str(&lc);
        }
        s = format!("? {s}\n{indent}:");
    } else {
        s.push(':');
        if let Some(kc) = &key_comment {
            let lc = line_comment(&s, &kctx.indent, &comment_string(kc));
            s.push_str(&lc);
        }
    }
    let (vsb, vcb, value_comment) = match value {
        Some(v) => (
            v.space_before,
            v.comment_before.clone().filter(|c| !c.is_empty()),
            v.comment.clone().filter(|c| !c.is_empty()),
        ),
        None => (false, None, None),
    };
    kctx.implicit_key = false;
    if !explicit_key && key_comment.is_none() && value.is_some_and(|v| v.scalar().is_some()) {
        kctx.indent_at_start = Some(js::utf16_len(&s) + 1);
    }
    let mut value_comment_done = false;
    let value_str = match value {
        Some(v) => stringify(st, v, &mut kctx, &mut Some(&mut value_comment_done))?,
        None => stringify_null_value(&kctx),
    };
    let mut ws = " ".to_string();
    if key_comment.is_some() || vsb || vcb.is_some() {
        ws = if vsb { "\n".into() } else { String::new() };
        if let Some(cb) = &vcb {
            ws.push_str(&format!(
                "\n{}",
                indent_comment(&comment_string(cb), &kctx.indent)
            ));
        }
        if value_str.is_empty() && kctx.in_flow != Some(true) {
            if ws == "\n" && value_comment.is_some() {
                ws = "\n\n".into();
            }
        } else {
            ws.push_str(&format!("\n{}", kctx.indent));
        }
    } else if !explicit_key && value.is_some_and(Node::is_collection) {
        let v = value.unwrap();
        let nl0 = value_str.find('\n');
        let flow = kctx.in_flow.unwrap_or(match &v.kind {
            Kind::Map { flow, items, .. } => *flow || items.is_empty(),
            Kind::Seq { flow, items, .. } => *flow || items.is_empty(),
            _ => false,
        });
        if nl0.is_some() || !flow {
            let mut has_props_line = false;
            let vs0 = value_str.chars().next();
            if let (Some(nl0), Some(c @ ('&' | '!'))) = (nl0, vs0) {
                let mut sp0 = value_str.find(' ');
                if c == '&'
                    && let Some(sp) = sp0
                    && sp < nl0
                    && value_str[sp + 1..].starts_with('!')
                {
                    sp0 = value_str[sp + 1..].find(' ').map(|x| x + sp + 1);
                }
                if sp0.is_none_or(|sp| nl0 < sp) {
                    has_props_line = true;
                }
            }
            if !has_props_line {
                ws = format!("\n{}", kctx.indent);
            }
        }
    } else if value_str.is_empty() || value_str.starts_with('\n') {
        ws = String::new();
    }
    s.push_str(&ws);
    s.push_str(&value_str);
    if kctx.in_flow == Some(true) {
        if value_comment_done && let Some(oc) = on_comment.as_mut() {
            **oc = true;
        }
    } else if let Some(vc) = value_comment.filter(|_| !value_comment_done) {
        let lc = line_comment(&s, &kctx.indent, &comment_string(&vc));
        s.push_str(&lc);
    }
    Ok(s)
}

/// stringify(null) via doc.createNode(null): a null scalar prints "null".
fn stringify_null_value(_ctx: &SCtx) -> String {
    "null".into()
}

// ------------------------------------------------------------------ stringifyString

fn contains_document_marker(s: &str) -> bool {
    s.split('\n')
        .any(|l| l.starts_with('%') || l.starts_with("---") || l.starts_with("..."))
}

fn stringify_string(
    st: &St,
    _sc: &Scalar,
    value: &str,
    ty: Option<ScalarType>,
    ctx: &mut SCtx,
    actual_string: bool,
) -> String {
    let mut ty = ty;
    if ty != Some(ScalarType::QuoteDouble)
        && value
            .encode_utf16()
            .any(|c| matches!(c, 0x00..=0x08 | 0x0B..=0x1F | 0x7F..=0x9F | 0xD800..=0xDFFF))
    {
        ty = Some(ScalarType::QuoteDouble);
    }
    let go = |t: Option<ScalarType>, ctx: &mut SCtx| -> Option<String> {
        Some(match t? {
            ScalarType::BlockFolded | ScalarType::BlockLiteral => quoted_string(value, ctx),
            ScalarType::QuoteDouble => double_quoted_string(value, ctx),
            ScalarType::QuoteSingle => single_quoted_string(value, ctx),
            ScalarType::Plain => plain_string(st, value, ty, ctx, actual_string),
        })
    };
    match go(ty, ctx) {
        Some(s) => s,
        None => go(Some(ScalarType::Plain), ctx).unwrap(),
    }
}

fn fold_opts(ctx: &SCtx) -> Option<usize> {
    ctx.indent_at_start
}

fn double_quoted_string(value: &str, ctx: &SCtx) -> String {
    let json: Vec<char> = js::quote(value).chars().collect();
    let implicit_key = ctx.implicit_key;
    let indent = if !ctx.indent.is_empty() {
        ctx.indent.clone()
    } else if contains_document_marker(value) {
        "  ".into()
    } else {
        String::new()
    };
    let at = |i: usize| json.get(i).copied();
    let slice = |a: usize, b: usize| -> String {
        json[a.min(json.len())..b.min(json.len()).max(a.min(json.len()))]
            .iter()
            .collect()
    };
    let mut out = String::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < json.len() {
        let mut ch = json[i];
        if ch == ' ' && at(i + 1) == Some('\\') && at(i + 2) == Some('n') {
            out.push_str(&slice(start, i));
            out.push_str("\\ ");
            i += 1;
            start = i;
            ch = '\\';
        }
        if ch == '\\' {
            match at(i + 1) {
                Some('u') => {
                    out.push_str(&slice(start, i));
                    let code = slice(i + 2, i + 6);
                    match code.as_str() {
                        "0000" => out.push_str("\\0"),
                        "0007" => out.push_str("\\a"),
                        "000b" => out.push_str("\\v"),
                        "001b" => out.push_str("\\e"),
                        "0085" => out.push_str("\\N"),
                        "00a0" => out.push_str("\\_"),
                        "2028" => out.push_str("\\L"),
                        "2029" => out.push_str("\\P"),
                        c if c.starts_with("00") => out.push_str(&format!("\\x{}", &c[2..])),
                        _ => out.push_str(&slice(i, i + 6)),
                    }
                    i += 5;
                    start = i + 1;
                }
                Some('n') => {
                    if implicit_key || at(i + 2) == Some('"') || json.len() < DQ_MIN_MULTI_LINE {
                        i += 1;
                    } else {
                        out.push_str(&slice(start, i));
                        out.push_str("\n\n");
                        while at(i + 2) == Some('\\')
                            && at(i + 3) == Some('n')
                            && at(i + 4) != Some('"')
                        {
                            out.push('\n');
                            i += 2;
                        }
                        out.push_str(&indent);
                        if at(i + 2) == Some(' ') {
                            out.push('\\');
                        }
                        i += 1;
                        start = i + 1;
                    }
                }
                _ => i += 1,
            }
        }
        i += 1;
    }
    let s = if start > 0 {
        format!("{out}{}", slice(start, json.len()))
    } else {
        json.iter().collect()
    };
    if implicit_key {
        s
    } else {
        fold_flow_lines(&s, &indent, Fold::Quoted, fold_opts(ctx))
    }
}

fn single_quoted_string(value: &str, ctx: &SCtx) -> String {
    if (ctx.implicit_key && value.contains('\n')) || has_ws_around_newline(value) {
        return double_quoted_string(value, ctx);
    }
    let indent = if !ctx.indent.is_empty() {
        ctx.indent.clone()
    } else if contains_document_marker(value) {
        "  ".into()
    } else {
        String::new()
    };
    let mut res = String::from("'");
    let v = value.replace('\'', "''");
    let mut chars = v.chars().peekable();
    while let Some(c) = chars.next() {
        res.push(c);
        if c == '\n' {
            while chars.peek() == Some(&'\n') {
                res.push(chars.next().unwrap());
            }
            res.push('\n');
            res.push_str(&indent);
        }
    }
    res.push('\'');
    if ctx.implicit_key {
        res
    } else {
        fold_flow_lines(&res, &indent, Fold::Flow, fold_opts(ctx))
    }
}

fn has_ws_around_newline(v: &str) -> bool {
    let b = v.as_bytes();
    (0..b.len()).any(|i| {
        b[i] == b'\n'
            && ((i > 0 && matches!(b[i - 1], b' ' | b'\t'))
                || matches!(b.get(i + 1), Some(b' ' | b'\t')))
    })
}

fn quoted_string(value: &str, ctx: &SCtx) -> String {
    let has_double = value.contains('"');
    let has_single = value.contains('\'');
    if has_double && !has_single {
        single_quoted_string(value, ctx)
    } else {
        double_quoted_string(value, ctx)
    }
}

fn plain_string(
    st: &St,
    value: &str,
    _ty: Option<ScalarType>,
    ctx: &mut SCtx,
    actual_string: bool,
) -> String {
    let implicit_key = ctx.implicit_key;
    let in_flow = ctx.in_flow == Some(true);
    if (implicit_key && value.contains('\n'))
        || (in_flow && value.contains(['[', ']', '{', '}', ',']))
    {
        return quoted_string(value, ctx);
    }
    if needs_quote(value) {
        return quoted_string(value, ctx);
    }
    if contains_document_marker(value)
        && (ctx.indent.is_empty() || (implicit_key && ctx.indent == ctx.indent_step))
    {
        return quoted_string(value, ctx);
    }
    let indent = ctx.indent.clone();
    let mut s = String::new();
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        s.push(c);
        if c == '\n' {
            while chars.peek() == Some(&'\n') {
                s.push(chars.next().unwrap());
            }
            s.push('\n');
            s.push_str(&indent);
        }
    }
    if actual_string {
        let hit = st.tags.iter().any(|e| {
            e.default == tags::Default::Yes
                && e.has_test
                && matches!(e.tag, Tag::Scalar(t) if t != ScalarTag::Str && t.test(&s))
        });
        if hit {
            return quoted_string(value, ctx);
        }
    }
    if implicit_key {
        s
    } else {
        fold_flow_lines(&s, &indent, Fold::Flow, fold_opts(ctx))
    }
}

/// /^[\n\t ,[\]{}#&*!|>'"%@`]|^[?-]$|^[?-][ \t]|[\n:][ \t]|[ \t]\n|[\n\t ]#|[\n\t :]$/
fn needs_quote(v: &str) -> bool {
    let b = v.as_bytes();
    if let Some(&f) = b.first() {
        if b"\n\t ,[]{}#&*!|>'\"%@`".contains(&f) {
            return true;
        }
        if (f == b'?' || f == b'-') && (b.len() == 1 || matches!(b[1], b' ' | b'\t')) {
            return true;
        }
    }
    for i in 0..b.len() {
        let n = b.get(i + 1).copied();
        if matches!(b[i], b'\n' | b':') && matches!(n, Some(b' ' | b'\t')) {
            return true;
        }
        if matches!(b[i], b' ' | b'\t') && n == Some(b'\n') {
            return true;
        }
        if matches!(b[i], b'\n' | b'\t' | b' ') && n == Some(b'#') {
            return true;
        }
    }
    matches!(b.last(), Some(b'\n' | b'\t' | b' ' | b':'))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fold {
    Flow,
    Quoted,
}

/// foldFlowLines(text, indent, mode, { indentAtStart, lineWidth: 80, minContentWidth: 20 }) over UTF-16 units.
fn fold_flow_lines(text: &str, indent: &str, mode: Fold, indent_at_start: Option<usize>) -> String {
    let t: Vec<u16> = text.encode_utf16().collect();
    let ind = indent.len();
    let line_width = LINE_WIDTH;
    let min_content = MIN_CONTENT_WIDTH;
    let end_step = (1 + min_content).max((1 + line_width as isize - ind as isize).max(0) as usize);
    if t.len() <= end_step {
        return text.to_string();
    }
    let mut folds: Vec<usize> = Vec::new();
    let mut escaped: HashSet<isize> = HashSet::new();
    let mut end = line_width as isize - ind as isize;
    if let Some(ias) = indent_at_start {
        if ias as isize > line_width as isize - (2usize.max(min_content)) as isize {
            folds.push(0);
        } else {
            end = line_width as isize - ias as isize;
        }
    }
    let mut split: Option<usize> = None;
    let mut prev: Option<u16> = None;
    let mut i: isize = -1;
    let mut esc_start: isize = -1;
    let mut esc_end: isize = -1;
    loop {
        i += 1;
        let Some(&c0) = t.get(i as usize) else { break };
        let mut ch = c0;
        if mode == Fold::Quoted && ch == 0x5C {
            esc_start = i;
            match t.get(i as usize + 1) {
                Some(0x78) => i += 3,
                Some(0x75) => i += 5,
                Some(0x55) => i += 9,
                _ => i += 1,
            }
            esc_end = i;
        }
        if ch == 0x0A {
            end = i + ind as isize + end_step as isize;
            split = None;
        } else {
            if ch == 0x20 && prev.is_some_and(|p| p != 0x20 && p != 0x0A && p != 0x09) {
                let next = t.get(i as usize + 1).copied();
                if next.is_some_and(|n| n != 0x20 && n != 0x0A && n != 0x09) {
                    split = Some(i as usize);
                }
            }
            if i >= end {
                if let Some(sp) = split.filter(|&s| s != 0) {
                    folds.push(sp);
                    end = sp as isize + end_step as isize;
                    split = None;
                } else if mode == Fold::Quoted {
                    while prev == Some(0x20) || prev == Some(0x09) {
                        prev = Some(ch);
                        i += 1;
                        ch = t.get(i as usize).copied().unwrap_or(0);
                    }
                    let j = if i > esc_end + 1 {
                        i - 2
                    } else {
                        esc_start - 1
                    };
                    if escaped.contains(&j) {
                        return text.to_string();
                    }
                    folds.push(j.max(0) as usize);
                    escaped.insert(j);
                    end = j + end_step as isize;
                    split = None;
                }
            }
        }
        prev = Some(ch);
    }
    if folds.is_empty() {
        return text.to_string();
    }
    let sl = |a: usize, b: usize| {
        String::from_utf16_lossy(&t[a.min(t.len())..b.min(t.len()).max(a.min(t.len()))])
    };
    let mut res = sl(0, folds[0]);
    for (k, &fold) in folds.iter().enumerate() {
        let e = folds
            .get(k + 1)
            .copied()
            .filter(|&f| f != 0)
            .unwrap_or(t.len());
        if fold == 0 {
            res = format!("\n{indent}{}", sl(0, e));
        } else {
            if mode == Fold::Quoted && escaped.contains(&(fold as isize)) {
                res.push_str(&format!("{}\\", sl(fold, fold + 1)));
            }
            res.push_str(&format!("\n{indent}{}", sl(fold + 1, e)));
        }
    }
    res
}
