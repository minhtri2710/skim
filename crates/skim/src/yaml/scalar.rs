//! yaml 2.9.1 compose/resolve-flow-scalar.js and compose/resolve-block-scalar.js, over UTF-16 code units.

use super::cst::{SourceToken, Token, Ty};
use super::lexer::Src;
use super::node::ScalarType;

pub type OnErr<'a> = dyn FnMut(ErrAt, &'static str, String) + 'a;

/// Where an error points: an offset (one unit), or a range.
#[derive(Clone, Copy, Debug)]
pub enum ErrAt {
    At(usize),
    Range(usize, usize),
}

pub struct Resolved {
    pub value: Vec<u16>,
    pub ty: Option<ScalarType>,
    pub comment: String,
    pub range: [usize; 3],
}

fn u(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// resolveEnd(end, offset, reqSpace, onError)
pub fn resolve_end(
    end: Option<&[SourceToken]>,
    mut offset: usize,
    req_space: bool,
    buf: &[u16],
    on_error: &mut OnErr,
) -> (String, usize) {
    let mut comment: Vec<u16> = Vec::new();
    let mut has_comment = false;
    if let Some(end) = end {
        let mut has_space = false;
        let mut sep: Vec<u16> = Vec::new();
        for t in end {
            let src = t.source.text(buf);
            match t.ty {
                Ty::Space => has_space = true,
                Ty::Comment => {
                    if req_space && !has_space {
                        on_error(tok_pos(t), "MISSING_CHAR", "Comments must be separated from other tokens by white space characters".into());
                    }
                    let cb: Vec<u16> = if src.len() > 1 {
                        src[1..].to_vec()
                    } else {
                        vec![0x20]
                    };
                    if !has_comment || comment.is_empty() {
                        comment = cb;
                    } else {
                        comment.extend(sep.iter());
                        comment.extend(cb);
                    }
                    has_comment = true;
                    sep.clear();
                }
                Ty::Newline => {
                    if !comment.is_empty() {
                        sep.extend_from_slice(src);
                    }
                    has_space = true;
                }
                ty => on_error(
                    tok_pos(t),
                    "UNEXPECTED_TOKEN",
                    format!("Unexpected {} at node end", ty.name()),
                ),
            }
            offset += t.source.len();
        }
    }
    (String::from_utf16_lossy(&comment), offset)
}

pub fn tok_pos(t: &SourceToken) -> ErrAt {
    ErrAt::Range(t.offset, t.offset + t.source.len())
}

pub fn resolve_flow_scalar(
    token: &Token,
    strict: bool,
    buf: &[u16],
    on_error: &mut OnErr,
) -> Resolved {
    let Token::FlowScalar {
        ty,
        offset,
        source,
        end,
        ..
    } = token
    else {
        unreachable!()
    };
    let offset = *offset;
    let src = source.text(buf);
    let (value, t) = {
        let mut rel =
            |r: usize, code: &'static str, msg: String| on_error(ErrAt::At(offset + r), code, msg);
        match ty {
            Ty::Scalar => (plain_value(src, &mut rel), ScalarType::Plain),
            Ty::SingleQuotedScalar => (single_quoted_value(src, &mut rel), ScalarType::QuoteSingle),
            Ty::DoubleQuotedScalar => (double_quoted_value(src, &mut rel), ScalarType::QuoteDouble),
            _ => {
                on_error(
                    ErrAt::Range(offset, offset + src.len()),
                    "UNEXPECTED_TOKEN",
                    format!("Expected a flow scalar value, but found: {}", ty.name()),
                );
                return Resolved {
                    value: Vec::new(),
                    ty: None,
                    comment: String::new(),
                    range: [offset, offset + src.len(), offset + src.len()],
                };
            }
        }
    };
    let value_end = offset + src.len();
    let (comment, re_off) = resolve_end(end.as_deref(), value_end, strict, buf, on_error);
    Resolved {
        value,
        ty: Some(t),
        comment,
        range: [offset, value_end, re_off],
    }
}

fn plain_value(src: &[u16], on_error: &mut dyn FnMut(usize, &'static str, String)) -> Vec<u16> {
    let bad = match src.first() {
        Some(0x09) => Some("a tab character".to_string()),
        Some(0x2C) => Some("flow indicator character ,".into()),
        Some(0x25) => Some("directive indicator character %".into()),
        Some(c @ (0x7C | 0x3E)) => Some(format!("block scalar indicator {}", *c as u8 as char)),
        Some(c @ (0x40 | 0x60)) => Some(format!("reserved character {}", *c as u8 as char)),
        _ => None,
    };
    if let Some(b) = bad {
        on_error(
            0,
            "BAD_SCALAR_START",
            format!("Plain value cannot start with {b}"),
        );
    }
    unfold_lines(src)
}

fn single_quoted_value(
    src: &[u16],
    on_error: &mut dyn FnMut(usize, &'static str, String),
) -> Vec<u16> {
    if src.last() != Some(&0x27) || src.len() == 1 {
        on_error(src.len(), "MISSING_CHAR", "Missing closing 'quote".into());
    }
    let inner = js_slice(src, 1, -1);
    let unf = unfold_lines(&inner);
    let mut out = Vec::with_capacity(unf.len());
    let mut i = 0;
    while i < unf.len() {
        if unf[i] == 0x27 && unf.get(i + 1) == Some(&0x27) {
            out.push(0x27);
            i += 2;
        } else {
            out.push(unf[i]);
            i += 1;
        }
    }
    out
}

/// String.prototype.slice(start, end) with a negative end.
fn js_slice(s: &[u16], start: usize, end_from_back: isize) -> Vec<u16> {
    let end = (s.len() as isize + end_from_back).max(0) as usize;
    if start >= end {
        Vec::new()
    } else {
        s[start..end].to_vec()
    }
}

fn is_ws(c: u16) -> bool {
    c == 0x20 || c == 0x09
}

/// Removes trailing [ \t]+ (the trimEnd RegExp).
fn trim_end_ws(s: &[u16]) -> &[u16] {
    let mut e = s.len();
    while e > 0 && is_ws(s[e - 1]) {
        e -= 1;
    }
    &s[..e]
}

fn trim_both_ws(s: &[u16]) -> &[u16] {
    let t = trim_end_ws(s);
    let mut b = 0;
    while b < t.len() && is_ws(t[b]) {
        b += 1;
    }
    &t[b..]
}

fn unfold_lines(src: &[u16]) -> Vec<u16> {
    // /(.*?)\r?\n/sy
    let next_line = |pos: usize| -> Option<(usize, usize, usize)> {
        let nl = src[pos..].iter().position(|&c| c == 0x0A)? + pos;
        let content_end = if nl > pos && src[nl - 1] == 0x0D {
            nl - 1
        } else {
            nl
        };
        Some((pos, content_end, nl + 1))
    };
    let Some((a, b, mut pos)) = next_line(0) else {
        return src.to_vec();
    };
    let mut res = trim_end_ws(&src[a..b]).to_vec();
    let mut sep: Vec<u16> = vec![0x20];
    while let Some((a, b, p)) = next_line(pos) {
        let lm = trim_both_ws(&src[a..b]);
        if lm.is_empty() {
            if sep == [0x0A] {
                res.extend_from_slice(&sep);
            } else {
                sep = vec![0x0A];
            }
        } else {
            res.extend_from_slice(&sep);
            res.extend_from_slice(lm);
            sep = vec![0x20];
        }
        pos = p;
    }
    let mut i = pos;
    while i < src.len() && is_ws(src[i]) {
        i += 1;
    }
    res.extend_from_slice(&sep);
    res.extend_from_slice(&src[i..]);
    res
}

fn double_quoted_value(
    src: &[u16],
    on_error: &mut dyn FnMut(usize, &'static str, String),
) -> Vec<u16> {
    let mut res: Vec<u16> = Vec::new();
    let at = |i: usize| src.get(i).copied();
    let mut i = 1usize;
    while i + 1 < src.len() {
        let ch = src[i];
        if ch == 0x0D && at(i + 1) == Some(0x0A) {
            i += 1;
            continue;
        }
        if ch == 0x0A {
            let (fold, off) = fold_newline(src, i);
            res.extend(fold);
            i = off;
        } else if ch == 0x5C {
            i += 1;
            let next = at(i);
            let cc: Option<&[u16]> = match next {
                Some(0x30) => Some(&[0]),
                Some(0x61) => Some(&[7]),
                Some(0x62) => Some(&[8]),
                Some(0x65) => Some(&[0x1B]),
                Some(0x66) => Some(&[0x0C]),
                Some(0x6E) => Some(&[0x0A]),
                Some(0x72) => Some(&[0x0D]),
                Some(0x74) => Some(&[0x09]),
                Some(0x76) => Some(&[0x0B]),
                Some(0x4E) => Some(&[0x85]),
                Some(0x5F) => Some(&[0xA0]),
                Some(0x4C) => Some(&[0x2028]),
                Some(0x50) => Some(&[0x2029]),
                Some(0x20) => Some(&[0x20]),
                Some(0x22) => Some(&[0x22]),
                Some(0x2F) => Some(&[0x2F]),
                Some(0x5C) => Some(&[0x5C]),
                Some(0x09) => Some(&[0x09]),
                _ => None,
            };
            if let Some(cc) = cc {
                res.extend_from_slice(cc);
            } else if next == Some(0x0A) {
                let mut n = at(i + 1);
                while n == Some(0x20) || n == Some(0x09) {
                    i += 1;
                    n = at(i + 1);
                }
            } else if next == Some(0x0D) && at(i + 1) == Some(0x0A) {
                i += 1;
                let mut n = at(i + 1);
                while n == Some(0x20) || n == Some(0x09) {
                    i += 1;
                    n = at(i + 1);
                }
            } else if matches!(next, Some(0x78 | 0x75 | 0x55)) {
                let length = match next {
                    Some(0x78) => 2,
                    Some(0x75) => 4,
                    _ => 8,
                };
                res.extend(parse_char_code(src, i + 1, length, on_error));
                i += length;
            } else {
                let raw = substr(src, i - 1, 2);
                on_error(
                    i - 1,
                    "BAD_DQ_ESCAPE",
                    format!("Invalid escape sequence {}", String::from_utf16_lossy(&raw)),
                );
                res.extend(raw);
            }
        } else if ch == 0x20 || ch == 0x09 {
            let ws_start = i;
            let mut n = at(i + 1);
            while n == Some(0x20) || n == Some(0x09) {
                i += 1;
                n = at(i + 1);
            }
            if n != Some(0x0A) && !(n == Some(0x0D) && at(i + 2) == Some(0x0A)) {
                if i > ws_start {
                    res.extend_from_slice(&src[ws_start..=i]);
                } else {
                    res.push(ch);
                }
            }
        } else {
            res.push(ch);
        }
        i += 1;
    }
    if src.last() != Some(&0x22) || src.len() == 1 {
        on_error(src.len(), "MISSING_CHAR", "Missing closing \"quote".into());
    }
    res
}

fn substr(s: &[u16], start: usize, len: usize) -> Vec<u16> {
    let a = start.min(s.len());
    let b = (start + len).min(s.len());
    s[a..b].to_vec()
}

fn fold_newline(src: &[u16], mut offset: usize) -> (Vec<u16>, usize) {
    let mut fold = Vec::new();
    let mut ch = src.get(offset + 1).copied();
    while matches!(ch, Some(0x20 | 0x09 | 0x0A | 0x0D)) {
        if ch == Some(0x0D) && src.get(offset + 2) != Some(&0x0A) {
            break;
        }
        if ch == Some(0x0A) {
            fold.push(0x0A);
        }
        offset += 1;
        ch = src.get(offset + 1).copied();
    }
    if fold.is_empty() {
        fold.push(0x20);
    }
    (fold, offset)
}

fn parse_char_code(
    src: &[u16],
    offset: usize,
    length: usize,
    on_error: &mut dyn FnMut(usize, &'static str, String),
) -> Vec<u16> {
    let cc = substr(src, offset, length);
    let ok = cc.len() == length && cc.iter().all(|&c| c < 128 && (c as u8).is_ascii_hexdigit());
    let code = if ok {
        u32::from_str_radix(&String::from_utf16_lossy(&cc), 16).ok()
    } else {
        None
    };
    match code {
        Some(c) if c <= 0x10FFFF => {
            if c >= 0x10000 {
                let c = c - 0x10000;
                vec![(0xD800 + (c >> 10)) as u16, (0xDC00 + (c & 0x3FF)) as u16]
            } else {
                vec![c as u16]
            }
        }
        _ => {
            let raw = substr(src, offset - 2, length + 2);
            on_error(
                offset - 2,
                "BAD_DQ_ESCAPE",
                format!("Invalid escape sequence {}", String::from_utf16_lossy(&raw)),
            );
            raw
        }
    }
}

struct Header {
    mode: u16,
    indent: usize,
    chomp: u16,
    comment: String,
    length: usize,
}

fn parse_block_scalar_header(
    offset: usize,
    props: &[Token],
    strict: bool,
    buf: &[u16],
    on_error: &mut OnErr,
) -> Option<Header> {
    let Some(Token::Source(h)) = props
        .first()
        .filter(|p| matches!(p, Token::Source(s) if s.ty == Ty::BlockScalarHeader))
    else {
        let p0 = &props[0];
        on_error(
            token_pos(p0, buf),
            "IMPOSSIBLE",
            "Block scalar header not found".into(),
        );
        return None;
    };
    let source = h.source.text(buf);
    let mode = source[0];
    let mut indent = 0usize;
    let mut chomp = 0u16;
    let mut error: Option<usize> = None;
    for (i, &ch) in source.iter().enumerate().skip(1) {
        if chomp == 0 && (ch == 0x2D || ch == 0x2B) {
            chomp = ch;
        } else {
            let n = if (0x30..=0x39).contains(&ch) {
                (ch - 0x30) as usize
            } else {
                0
            };
            if indent == 0 && n != 0 {
                indent = n;
            } else if error.is_none() {
                error = Some(offset + i);
            }
        }
    }
    if let Some(e) = error {
        on_error(
            ErrAt::At(e),
            "UNEXPECTED_TOKEN",
            format!(
                "Block scalar header includes extra characters: {}",
                String::from_utf16_lossy(source)
            ),
        );
    }
    let mut has_space = false;
    let mut comment = String::new();
    let mut length = source.len();
    for t in &props[1..] {
        match t {
            Token::Source(st) => match st.ty {
                Ty::Space => {
                    has_space = true;
                    length += st.source.len();
                }
                Ty::Newline => length += st.source.len(),
                Ty::Comment => {
                    if strict && !has_space {
                        on_error(tok_pos(st), "MISSING_CHAR", "Comments must be separated from other tokens by white space characters".into());
                    }
                    length += st.source.len();
                    comment = String::from_utf16_lossy(&st.source.text(buf)[1..]);
                }
                ty => {
                    on_error(
                        tok_pos(st),
                        "UNEXPECTED_TOKEN",
                        format!("Unexpected token in block scalar header: {}", ty.name()),
                    );
                    length += st.source.len();
                }
            },
            Token::Error {
                message,
                source,
                offset,
            } => {
                on_error(
                    ErrAt::Range(*offset, offset + source.len()),
                    "UNEXPECTED_TOKEN",
                    message.clone(),
                );
                length += source.len();
            }
            other => {
                on_error(
                    token_pos(other, buf),
                    "UNEXPECTED_TOKEN",
                    format!(
                        "Unexpected token in block scalar header: {}",
                        other.type_name()
                    ),
                );
                if let Some(s) = token_source(other) {
                    length += s.len();
                }
            }
        }
    }
    Some(Header {
        mode,
        indent,
        chomp,
        comment,
        length,
    })
}

/// The string `source` of a token, when it has one.
pub fn token_source(t: &Token) -> Option<Src> {
    match t {
        Token::Source(s) => Some(s.source),
        Token::Directive { source, .. }
        | Token::Error { source, .. }
        | Token::DocEnd { source, .. }
        | Token::FlowScalar { source, .. }
        | Token::BlockScalar { source, .. } => Some(*source),
        _ => None,
    }
}

/// getErrorPos(token)
pub fn token_pos(t: &Token, _buf: &[u16]) -> ErrAt {
    let o = t.offset();
    match token_source(t) {
        Some(s) => ErrAt::Range(o, o + s.len()),
        None => ErrAt::Range(o, o + 1),
    }
}

pub fn resolve_block_scalar(
    at_root: bool,
    scalar: &Token,
    strict: bool,
    buf: &[u16],
    on_error: &mut OnErr,
) -> Resolved {
    let Token::BlockScalar {
        offset,
        indent: sindent,
        props,
        source,
    } = scalar
    else {
        unreachable!()
    };
    let start = *offset;
    let Some(header) = parse_block_scalar_header(start, props, strict, buf, on_error) else {
        return Resolved {
            value: Vec::new(),
            ty: None,
            comment: String::new(),
            range: [start, start, start],
        };
    };
    let ty = if header.mode == 0x3E {
        ScalarType::BlockFolded
    } else {
        ScalarType::BlockLiteral
    };
    let src = source.text(buf);
    let lines: Vec<(&[u16], &[u16])> = if src.is_empty() {
        Vec::new()
    } else {
        split_lines(src)
    };
    let mut chomp_start = lines.len();
    for i in (0..lines.len()).rev() {
        let content = lines[i].1;
        if content.is_empty() || content == [0x0D] {
            chomp_start = i;
        } else {
            break;
        }
    }
    if chomp_start == 0 {
        let value = if header.chomp == 0x2B && !lines.is_empty() {
            vec![0x0Au16; 1.max(lines.len() - 1)]
        } else {
            Vec::new()
        };
        let mut end = start + header.length;
        end += src.len();
        return Resolved {
            value,
            ty: Some(ty),
            comment: header.comment,
            range: [start, end, end],
        };
    }
    let mut trim_indent = *sindent + header.indent;
    let mut offset = start + header.length;
    let mut content_start = 0;
    for (i, &(indent, content)) in lines.iter().enumerate().take(chomp_start) {
        if content.is_empty() || content == [0x0D] {
            if header.indent == 0 && indent.len() > trim_indent {
                trim_indent = indent.len();
            }
        } else {
            if indent.len() < trim_indent {
                on_error(ErrAt::At(offset + indent.len()), "MISSING_CHAR", "Block scalars with more-indented leading empty lines must use an explicit indentation indicator".into());
            }
            if header.indent == 0 {
                trim_indent = indent.len();
            }
            content_start = i;
            if trim_indent == 0 && !at_root {
                on_error(
                    ErrAt::At(offset),
                    "BAD_INDENT",
                    "Block scalar values in collections must be indented".into(),
                );
            }
            break;
        }
        offset += indent.len() + content.len() + 1;
    }
    for i in (chomp_start..lines.len()).rev() {
        if lines[i].0.len() > trim_indent {
            chomp_start = i + 1;
        }
    }
    let slice_from = |s: &[u16], n: usize| -> Vec<u16> {
        if n >= s.len() {
            Vec::new()
        } else {
            s[n..].to_vec()
        }
    };
    let mut value: Vec<u16> = Vec::new();
    let mut sep: Vec<u16> = Vec::new();
    let mut prev_more_indented = false;
    for &(indent, _) in lines.iter().take(content_start) {
        value.extend(slice_from(indent, trim_indent));
        value.push(0x0A);
    }
    for &(indent0, content0) in lines.iter().take(chomp_start).skip(content_start) {
        let mut indent: &[u16] = indent0;
        let mut content: &[u16] = content0;
        offset += indent.len() + content.len() + 1;
        let crlf = content.last() == Some(&0x0D);
        if crlf {
            content = &content[..content.len() - 1];
        }
        if !content.is_empty() && indent.len() < trim_indent {
            let what = if header.indent != 0 {
                "explicit indentation indicator"
            } else {
                "first line"
            };
            on_error(
                ErrAt::At(offset - content.len() - if crlf { 2 } else { 1 }),
                "BAD_INDENT",
                format!("Block scalar lines must not be less indented than their {what}"),
            );
            indent = &[];
        }
        if ty == ScalarType::BlockLiteral {
            value.extend_from_slice(&sep);
            value.extend(slice_from(indent, trim_indent));
            value.extend_from_slice(content);
            sep = vec![0x0A];
        } else if indent.len() > trim_indent || content.first() == Some(&0x09) {
            if sep == [0x20] {
                sep = vec![0x0A];
            } else if !prev_more_indented && sep == [0x0A] {
                sep = vec![0x0A, 0x0A];
            }
            value.extend_from_slice(&sep);
            value.extend(slice_from(indent, trim_indent));
            value.extend_from_slice(content);
            sep = vec![0x0A];
            prev_more_indented = true;
        } else if content.is_empty() {
            if sep == [0x0A] {
                value.push(0x0A);
            } else {
                sep = vec![0x0A];
            }
        } else {
            value.extend_from_slice(&sep);
            value.extend_from_slice(content);
            sep = vec![0x20];
            prev_more_indented = false;
        }
    }
    match header.chomp {
        0x2D => {}
        0x2B => {
            for &(indent, _) in lines.iter().skip(chomp_start) {
                value.push(0x0A);
                value.extend(slice_from(indent, trim_indent));
            }
            if value.last() != Some(&0x0A) {
                value.push(0x0A);
            }
        }
        _ => value.push(0x0A),
    }
    let end = start + header.length + src.len();
    Resolved {
        value,
        ty: Some(ty),
        comment: header.comment,
        range: [start, end, end],
    }
}

/// splitLines(source): [indent, content] pairs from source.split(/\n( *)/).
fn split_lines(src: &[u16]) -> Vec<(&[u16], &[u16])> {
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut seg_start = 0;
    let mut i = 0;
    let mut indents: Vec<(usize, usize)> = Vec::new();
    while i < src.len() {
        if src[i] == 0x0A {
            parts.push((seg_start, i));
            let s = i + 1;
            let mut e = s;
            while e < src.len() && src[e] == 0x20 {
                e += 1;
            }
            indents.push((s, e));
            seg_start = e;
            i = e;
        } else {
            i += 1;
        }
    }
    parts.push((seg_start, src.len()));
    let first = &src[parts[0].0..parts[0].1];
    let sp = first.iter().take_while(|&&c| c == 0x20).count();
    let mut lines = vec![(&first[..sp], &first[sp..])];
    for (k, &(s, e)) in indents.iter().enumerate() {
        let (cs, ce) = parts[k + 1];
        lines.push((&src[s..e], &src[cs..ce]));
    }
    lines
}

#[allow(dead_code)]
pub(crate) fn utf16(s: &str) -> Vec<u16> {
    u(s)
}
