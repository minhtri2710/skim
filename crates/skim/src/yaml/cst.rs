//! Port of yaml 2.9.1 parse/cst.js and parse/parser.js: lexemes to CST tokens.

use super::lexer::{BOM, DOCUMENT, FLOW_END, Lexer, SCALAR, Src};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    ByteOrderMark,
    DocMode,
    FlowErrorEnd,
    Scalar,
    DocStart,
    DocEnd,
    Newline,
    SeqItemInd,
    ExplicitKeyInd,
    MapValueInd,
    FlowMapStart,
    FlowMapEnd,
    FlowSeqStart,
    FlowSeqEnd,
    Comma,
    Space,
    Comment,
    DirectiveLine,
    Alias,
    Anchor,
    Tag,
    SingleQuotedScalar,
    DoubleQuotedScalar,
    BlockScalarHeader,
}

impl Ty {
    pub fn name(self) -> &'static str {
        match self {
            Ty::ByteOrderMark => "byte-order-mark",
            Ty::DocMode => "doc-mode",
            Ty::FlowErrorEnd => "flow-error-end",
            Ty::Scalar => "scalar",
            Ty::DocStart => "doc-start",
            Ty::DocEnd => "doc-end",
            Ty::Newline => "newline",
            Ty::SeqItemInd => "seq-item-ind",
            Ty::ExplicitKeyInd => "explicit-key-ind",
            Ty::MapValueInd => "map-value-ind",
            Ty::FlowMapStart => "flow-map-start",
            Ty::FlowMapEnd => "flow-map-end",
            Ty::FlowSeqStart => "flow-seq-start",
            Ty::FlowSeqEnd => "flow-seq-end",
            Ty::Comma => "comma",
            Ty::Space => "space",
            Ty::Comment => "comment",
            Ty::DirectiveLine => "directive-line",
            Ty::Alias => "alias",
            Ty::Anchor => "anchor",
            Ty::Tag => "tag",
            Ty::SingleQuotedScalar => "single-quoted-scalar",
            Ty::DoubleQuotedScalar => "double-quoted-scalar",
            Ty::BlockScalarHeader => "block-scalar-header",
        }
    }
}

/// tokenType(source)
pub fn token_type(src: Src, buf: &[u16]) -> Option<Ty> {
    if let Src::Sym(c) = src {
        return Some(match c {
            BOM => Ty::ByteOrderMark,
            DOCUMENT => Ty::DocMode,
            FLOW_END => Ty::FlowErrorEnd,
            SCALAR => Ty::Scalar,
            _ => return None,
        });
    }
    let s = src.text(buf);
    let lit = |t: &str| s.iter().copied().eq(t.encode_utf16());
    if s == [BOM] {
        return Some(Ty::ByteOrderMark);
    }
    if s == [DOCUMENT] {
        return Some(Ty::DocMode);
    }
    if s == [FLOW_END] {
        return Some(Ty::FlowErrorEnd);
    }
    if s == [SCALAR] {
        return Some(Ty::Scalar);
    }
    if lit("---") {
        return Some(Ty::DocStart);
    }
    if lit("...") {
        return Some(Ty::DocEnd);
    }
    if s.is_empty() || lit("\n") || lit("\r\n") {
        return Some(Ty::Newline);
    }
    if s.len() == 1 {
        let t = match s[0] {
            0x2D => Some(Ty::SeqItemInd),
            0x3F => Some(Ty::ExplicitKeyInd),
            0x3A => Some(Ty::MapValueInd),
            0x7B => Some(Ty::FlowMapStart),
            0x7D => Some(Ty::FlowMapEnd),
            0x5B => Some(Ty::FlowSeqStart),
            0x5D => Some(Ty::FlowSeqEnd),
            0x2C => Some(Ty::Comma),
            _ => None,
        };
        if t.is_some() {
            return t;
        }
    }
    Some(match s[0] {
        0x20 | 0x09 => Ty::Space,
        0x23 => Ty::Comment,
        0x25 => Ty::DirectiveLine,
        0x2A => Ty::Alias,
        0x26 => Ty::Anchor,
        0x21 => Ty::Tag,
        0x27 => Ty::SingleQuotedScalar,
        0x22 => Ty::DoubleQuotedScalar,
        0x7C | 0x3E => Ty::BlockScalarHeader,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct SourceToken {
    pub ty: Ty,
    pub offset: usize,
    pub indent: usize,
    pub source: Src,
}

#[derive(Clone, Debug, Default)]
pub struct Item {
    pub start: Vec<SourceToken>,
    /// None: no key property; Some(None): key: null.
    pub key: Option<Option<Box<Token>>>,
    pub sep: Option<Vec<SourceToken>>,
    pub value: Option<Box<Token>>,
    pub explicit_key: bool,
}

impl Item {
    fn start(start: Vec<SourceToken>) -> Item {
        Item {
            start,
            ..Item::default()
        }
    }

    pub fn key_token(&self) -> Option<&Token> {
        self.key.as_ref().and_then(|k| k.as_deref())
    }
}

#[derive(Clone, Debug)]
pub enum Token {
    Source(SourceToken),
    Directive {
        offset: usize,
        source: Src,
    },
    Error {
        offset: usize,
        message: String,
        source: Src,
    },
    Document {
        offset: usize,
        start: Vec<SourceToken>,
        value: Option<Box<Token>>,
        end: Option<Vec<SourceToken>>,
    },
    DocEnd {
        offset: usize,
        source: Src,
        end: Option<Vec<SourceToken>>,
    },
    /// alias, scalar, single-quoted-scalar or double-quoted-scalar
    FlowScalar {
        ty: Ty,
        offset: usize,
        indent: usize,
        source: Src,
        end: Option<Vec<SourceToken>>,
    },
    BlockScalar {
        offset: usize,
        indent: usize,
        props: Vec<Token>,
        source: Src,
    },
    BlockMap {
        offset: usize,
        indent: usize,
        items: Vec<Item>,
    },
    BlockSeq {
        offset: usize,
        indent: usize,
        items: Vec<Item>,
    },
    FlowCollection {
        offset: usize,
        indent: usize,
        start: SourceToken,
        items: Vec<Item>,
        end: Vec<SourceToken>,
    },
}

impl Token {
    pub fn type_name(&self) -> &'static str {
        match self {
            Token::Source(s) => s.ty.name(),
            Token::Directive { .. } => "directive",
            Token::Error { .. } => "error",
            Token::Document { .. } => "document",
            Token::DocEnd { .. } => "doc-end",
            Token::FlowScalar { ty, .. } => ty.name(),
            Token::BlockScalar { .. } => "block-scalar",
            Token::BlockMap { .. } => "block-map",
            Token::BlockSeq { .. } => "block-seq",
            Token::FlowCollection { .. } => "flow-collection",
        }
    }

    pub fn offset(&self) -> usize {
        match self {
            Token::Source(s) => s.offset,
            Token::Directive { offset, .. }
            | Token::Error { offset, .. }
            | Token::Document { offset, .. }
            | Token::DocEnd { offset, .. }
            | Token::FlowScalar { offset, .. }
            | Token::BlockScalar { offset, .. }
            | Token::BlockMap { offset, .. }
            | Token::BlockSeq { offset, .. }
            | Token::FlowCollection { offset, .. } => *offset,
        }
    }

    fn indent(&self) -> Option<usize> {
        match self {
            Token::Source(s) => Some(s.indent),
            Token::FlowScalar { indent, .. }
            | Token::BlockScalar { indent, .. }
            | Token::BlockMap { indent, .. }
            | Token::BlockSeq { indent, .. }
            | Token::FlowCollection { indent, .. } => Some(*indent),
            _ => None,
        }
    }

    /// The token's `end` array when it exists (`Array.isArray(token.end)`).
    fn end_vec(&mut self) -> Option<&mut Vec<SourceToken>> {
        match self {
            Token::FlowCollection { end, .. } => Some(end),
            t => t.end_mut().and_then(|e| e.as_mut()),
        }
    }

    /// The optional `end` property of tokens that may lack one.
    fn end_mut(&mut self) -> Option<&mut Option<Vec<SourceToken>>> {
        match self {
            Token::FlowScalar { end, .. }
            | Token::Document { end, .. }
            | Token::DocEnd { end, .. } => Some(end),
            _ => None,
        }
    }

    fn items_mut(&mut self) -> Option<&mut Vec<Item>> {
        match self {
            Token::BlockMap { items, .. }
            | Token::BlockSeq { items, .. }
            | Token::FlowCollection { items, .. } => Some(items),
            _ => None,
        }
    }

    fn is_flow(&self) -> bool {
        matches!(
            self,
            Token::FlowScalar { .. } | Token::FlowCollection { .. }
        )
    }
}

fn includes(list: &[SourceToken], ty: Ty) -> bool {
    list.iter().any(|t| t.ty == ty)
}

fn find_non_empty_index(list: &[SourceToken]) -> Option<usize> {
    list.iter()
        .position(|t| !matches!(t.ty, Ty::Space | Ty::Comment | Ty::Newline))
}

fn is_flow_token(t: Option<&Token>) -> bool {
    matches!(
        t,
        Some(Token::FlowScalar { .. } | Token::FlowCollection { .. })
    )
}

/// getPrevProps(parent): the props list a new key would take its start from.
fn prev_props(parent: &mut Token) -> Option<&mut Vec<SourceToken>> {
    match parent {
        Token::Document { start, .. } => Some(start),
        Token::BlockMap { items, .. } => {
            let it = items.last_mut().unwrap();
            Some(if let Some(sep) = it.sep.as_mut() {
                sep
            } else {
                &mut it.start
            })
        }
        Token::BlockSeq { items, .. } => Some(&mut items.last_mut().unwrap().start),
        _ => None,
    }
}

/// getFirstKeyStartProps(prev): splices off the trailing props after the last indicator or newline.
fn first_key_start_props(prev: Option<&mut Vec<SourceToken>>) -> Vec<SourceToken> {
    let Some(prev) = prev else { return Vec::new() };
    if prev.is_empty() {
        return Vec::new();
    }
    let mut i = prev.len() as isize;
    loop {
        i -= 1;
        if i < 0 {
            break;
        }
        if matches!(
            prev[i as usize].ty,
            Ty::DocStart | Ty::ExplicitKeyInd | Ty::MapValueInd | Ty::SeqItemInd | Ty::Newline
        ) {
            break;
        }
    }
    loop {
        i += 1;
        if !(i >= 0 && (i as usize) < prev.len() && prev[i as usize].ty == Ty::Space) {
            break;
        }
    }
    let i = (i.max(0) as usize).min(prev.len());
    prev.split_off(i)
}

fn fix_flow_seq_items(fc: &mut Token) {
    let Token::FlowCollection { start, items, .. } = fc else {
        return;
    };
    if start.ty != Ty::FlowSeqStart {
        return;
    }
    for it in items.iter_mut() {
        if it.sep.is_some()
            && it.value.is_none()
            && !includes(&it.start, Ty::ExplicitKeyInd)
            && !includes(it.sep.as_ref().unwrap(), Ty::MapValueInd)
        {
            if let Some(Some(k)) = it.key.take() {
                it.value = Some(k);
            }
            let sep = it.sep.take().unwrap();
            match it.value.as_deref_mut() {
                Some(v) if v.is_flow() => match v {
                    Token::FlowCollection { end, .. } => end.extend(sep),
                    other => {
                        let e = other.end_mut().unwrap();
                        match e {
                            Some(e) => e.extend(sep),
                            None => *e = Some(sep),
                        }
                    }
                },
                _ => it.start.extend(sep),
            }
        }
    }
}

pub struct Parser<'a> {
    buf: &'a [u16],
    at_new_line: bool,
    at_scalar: bool,
    indent: usize,
    offset: usize,
    on_key_line: bool,
    stack: Vec<Token>,
    source: Src,
    ty: Option<Ty>,
    out: Vec<Token>,
    /// Line start offsets (the LineCounter fed by onNewLine).
    pub line_starts: Vec<usize>,
}

impl<'a> Parser<'a> {
    /// All CST tokens of a complete source, and the line-start offsets.
    pub fn parse(buf: &'a [u16]) -> (Vec<Token>, Vec<usize>) {
        let mut p = Parser {
            buf,
            at_new_line: true,
            at_scalar: false,
            indent: 0,
            offset: 0,
            on_key_line: false,
            stack: Vec::new(),
            source: Src::Buf(0, 0),
            ty: None,
            out: Vec::new(),
            line_starts: vec![0],
        };
        for lexeme in Lexer::lex(buf) {
            p.next(lexeme);
        }
        while !p.stack.is_empty() {
            p.pop(None);
        }
        (p.out, p.line_starts)
    }

    fn on_new_line(&mut self, offset: usize) {
        self.line_starts.push(offset);
    }

    fn ty(&self) -> Ty {
        self.ty.unwrap()
    }

    fn next(&mut self, source: Src) {
        self.source = source;
        if self.at_scalar {
            self.at_scalar = false;
            self.step();
            self.offset += source.len();
            return;
        }
        let ty = token_type(source, self.buf);
        match ty {
            None => {
                let message = format!(
                    "Not a YAML token: {}",
                    String::from_utf16_lossy(source.text(self.buf))
                );
                self.pop(Some(Token::Error {
                    offset: self.offset,
                    message,
                    source,
                }));
                self.offset += source.len();
            }
            Some(Ty::Scalar) => {
                self.at_new_line = false;
                self.at_scalar = true;
                self.ty = Some(Ty::Scalar);
            }
            Some(t) => {
                self.ty = Some(t);
                self.step();
                match t {
                    Ty::Newline => {
                        self.at_new_line = true;
                        self.indent = 0;
                        let o = self.offset + source.len();
                        self.on_new_line(o);
                    }
                    Ty::Space => {
                        if self.at_new_line && source.text(self.buf)[0] == 0x20 {
                            self.indent += source.len();
                        }
                    }
                    Ty::ExplicitKeyInd | Ty::MapValueInd | Ty::SeqItemInd => {
                        if self.at_new_line {
                            self.indent += source.len();
                        }
                    }
                    Ty::DocMode | Ty::FlowErrorEnd => return,
                    _ => self.at_new_line = false,
                }
                self.offset += source.len();
            }
        }
    }

    fn source_token(&self) -> SourceToken {
        SourceToken {
            ty: self.ty(),
            offset: self.offset,
            indent: self.indent,
            source: self.source,
        }
    }

    fn step(&mut self) {
        let top_is_doc_end = matches!(self.stack.last(), Some(Token::DocEnd { .. }));
        if self.ty() == Ty::DocEnd && !top_is_doc_end {
            while !self.stack.is_empty() {
                self.pop(None);
            }
            self.stack.push(Token::DocEnd {
                offset: self.offset,
                source: self.source,
                end: None,
            });
            return;
        }
        let Some(top) = self.stack.last() else {
            return self.stream();
        };
        match top {
            Token::Document { .. } => self.document(),
            Token::FlowScalar { .. } => self.scalar(),
            Token::BlockScalar { .. } => self.block_scalar(),
            Token::BlockMap { .. } => self.block_map(),
            Token::BlockSeq { .. } => self.block_sequence(),
            Token::FlowCollection { .. } => self.flow_collection(),
            Token::DocEnd { .. } => self.document_end(),
            _ => self.pop(None),
        }
    }

    fn top(&mut self) -> &mut Token {
        self.stack.last_mut().unwrap()
    }

    fn pop(&mut self, error: Option<Token>) {
        let token = match error {
            Some(e) => Some(e),
            None => self.stack.pop(),
        };
        let Some(mut token) = token else {
            self.out.push(Token::Error {
                offset: self.offset,
                message: "Tried to pop an empty stack".into(),
                source: Src::Buf(0, 0),
            });
            return;
        };
        if self.stack.is_empty() {
            self.out.push(token);
            return;
        }
        let top = self.stack.last_mut().unwrap();
        if let Token::BlockScalar { indent, .. } = &mut token {
            *indent = top.indent().unwrap_or(0);
        } else if let (Token::FlowCollection { indent, .. }, Token::Document { .. }) =
            (&mut token, &*top)
        {
            *indent = 0;
        }
        if matches!(token, Token::FlowCollection { .. }) {
            fix_flow_seq_items(&mut token);
        }
        let token_is_block_coll = matches!(token, Token::BlockMap { .. } | Token::BlockSeq { .. });
        match top {
            Token::Document { value, .. } => *value = Some(Box::new(token)),
            Token::BlockScalar { props, .. } => props.push(token),
            Token::BlockMap { items, .. } => {
                let it = items.last_mut().unwrap();
                if it.value.is_some() {
                    items.push(Item {
                        key: Some(Some(Box::new(token))),
                        sep: Some(Vec::new()),
                        ..Item::default()
                    });
                    self.on_key_line = true;
                    return;
                } else if it.sep.is_some() {
                    it.value = Some(Box::new(token));
                } else {
                    it.key = Some(Some(Box::new(token)));
                    it.sep = Some(Vec::new());
                    self.on_key_line = !it.explicit_key;
                    return;
                }
            }
            Token::BlockSeq { items, .. } => {
                let it = items.last_mut().unwrap();
                if it.value.is_some() {
                    items.push(Item {
                        value: Some(Box::new(token)),
                        ..Item::default()
                    });
                } else {
                    it.value = Some(Box::new(token));
                }
            }
            Token::FlowCollection { items, .. } => {
                match items.last_mut() {
                    None => items.push(Item {
                        key: Some(Some(Box::new(token))),
                        sep: Some(Vec::new()),
                        ..Item::default()
                    }),
                    Some(it) if it.value.is_some() => items.push(Item {
                        key: Some(Some(Box::new(token))),
                        sep: Some(Vec::new()),
                        ..Item::default()
                    }),
                    Some(it) if it.sep.is_some() => it.value = Some(Box::new(token)),
                    Some(it) => {
                        it.key = Some(Some(Box::new(token)));
                        it.sep = Some(Vec::new());
                    }
                }
                return;
            }
            _ => {
                self.pop(None);
                self.pop(Some(token));
                return;
            }
        }
        let top = self.stack.last_mut().unwrap();
        if matches!(
            top,
            Token::Document { .. } | Token::BlockMap { .. } | Token::BlockSeq { .. }
        ) && token_is_block_coll
        {
            // the token was just moved into top; reach it again
            let tok: &mut Token = match top {
                Token::Document { value, .. } => value.as_deref_mut().unwrap(),
                Token::BlockMap { items, .. } | Token::BlockSeq { items, .. } => {
                    items.last_mut().unwrap().value.as_deref_mut().unwrap()
                }
                _ => unreachable!(),
            };
            let t_indent = tok.indent().unwrap();
            let titems = tok.items_mut().unwrap();
            let moved = match titems.last() {
                Some(last)
                    if last.sep.is_none()
                        && last.value.is_none()
                        && !last.start.is_empty()
                        && find_non_empty_index(&last.start).is_none()
                        && (t_indent == 0
                            || last
                                .start
                                .iter()
                                .all(|st| st.ty != Ty::Comment || st.indent < t_indent)) =>
                {
                    Some(titems.pop().unwrap().start)
                }
                _ => None,
            };
            if let Some(start) = moved {
                match top {
                    Token::Document { end, .. } => *end = Some(start),
                    Token::BlockMap { items, .. } | Token::BlockSeq { items, .. } => {
                        items.push(Item::start(start))
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    fn stream(&mut self) {
        match self.ty() {
            Ty::DirectiveLine => self.out.push(Token::Directive {
                offset: self.offset,
                source: self.source,
            }),
            Ty::ByteOrderMark | Ty::Space | Ty::Comment | Ty::Newline => {
                let st = self.source_token();
                self.out.push(Token::Source(st));
            }
            Ty::DocMode | Ty::DocStart => {
                let mut start = Vec::new();
                if self.ty() == Ty::DocStart {
                    start.push(self.source_token());
                }
                self.stack.push(Token::Document {
                    offset: self.offset,
                    start,
                    value: None,
                    end: None,
                });
            }
            t => self.out.push(Token::Error {
                offset: self.offset,
                message: format!("Unexpected {} token in YAML stream", t.name()),
                source: self.source,
            }),
        }
    }

    fn document(&mut self) {
        let st = self.source_token();
        let ty = self.ty();
        let Token::Document { start, value, .. } = self.top() else {
            unreachable!()
        };
        if value.is_some() {
            return self.line_end();
        }
        match ty {
            Ty::DocStart => {
                if find_non_empty_index(start).is_some() {
                    self.pop(None);
                    self.step();
                } else {
                    start.push(st);
                }
                return;
            }
            Ty::Anchor | Ty::Tag | Ty::Space | Ty::Comment | Ty::Newline => {
                start.push(st);
                return;
            }
            _ => {}
        }
        let n = self.stack.len() - 1;
        match self.start_block_value(n) {
            Some(bv) => self.stack.push(bv),
            None => self.out.push(Token::Error {
                offset: self.offset,
                message: format!("Unexpected {} token in YAML document", ty.name()),
                source: self.source,
            }),
        }
    }

    fn scalar(&mut self) {
        if self.ty() == Ty::MapValueInd {
            let n = self.stack.len();
            let start = if n >= 2 {
                first_key_start_props(prev_props(&mut self.stack[n - 2]))
            } else {
                Vec::new()
            };
            let st = self.source_token();
            let mut scalar = self.stack.pop().unwrap();
            let Token::FlowScalar {
                offset,
                indent,
                end,
                ..
            } = &mut scalar
            else {
                unreachable!()
            };
            let (offset, indent) = (*offset, *indent);
            let sep = match end.take() {
                Some(mut e) => {
                    e.push(st);
                    e
                }
                None => vec![st],
            };
            self.on_key_line = true;
            self.stack.push(Token::BlockMap {
                offset,
                indent,
                items: vec![Item {
                    start,
                    key: Some(Some(Box::new(scalar))),
                    sep: Some(sep),
                    ..Item::default()
                }],
            });
        } else {
            self.line_end();
        }
    }

    fn block_scalar(&mut self) {
        let st = self.source_token();
        match self.ty() {
            Ty::Space | Ty::Comment | Ty::Newline => {
                let Token::BlockScalar { props, .. } = self.top() else {
                    unreachable!()
                };
                props.push(Token::Source(st));
            }
            Ty::Scalar => {
                let src = self.source;
                let Token::BlockScalar { source, .. } = self.top() else {
                    unreachable!()
                };
                *source = src;
                self.at_new_line = true;
                self.indent = 0;
                let text = src.text(self.buf);
                for (i, &c) in text.iter().enumerate() {
                    if c == 0x0A {
                        let o = self.offset + i + 1;
                        self.on_new_line(o);
                    }
                }
                self.pop(None);
            }
            _ => {
                self.pop(None);
                self.step();
            }
        }
    }

    fn block_map(&mut self) {
        let st = self.source_token();
        let ty = self.ty();
        let self_indent = self.indent;
        let at_indented =
            |p: &Self, start: &[SourceToken], indent: usize| p.at_indented_comment(start, indent);
        {
            let is_comment_indented = {
                let Token::BlockMap { indent, items, .. } = self.stack.last().unwrap() else {
                    unreachable!()
                };
                at_indented(self, &items.last().unwrap().start, *indent)
            };
            let Token::BlockMap { items, .. } = self.top() else {
                unreachable!()
            };
            let n_items = items.len();
            match ty {
                Ty::Newline => {
                    self.on_key_line = false;
                    let Token::BlockMap { items, .. } = self.top() else {
                        unreachable!()
                    };
                    let it = items.last_mut().unwrap();
                    if let Some(v) = it.value.as_deref_mut() {
                        let last_is_comment = v
                            .end_vec()
                            .and_then(|e| e.last())
                            .is_some_and(|l| l.ty == Ty::Comment);
                        if last_is_comment {
                            v.end_vec().unwrap().push(st);
                        } else {
                            items.push(Item::start(vec![st]));
                        }
                    } else if let Some(sep) = it.sep.as_mut() {
                        sep.push(st);
                    } else {
                        it.start.push(st);
                    }
                    return;
                }
                Ty::Space | Ty::Comment => {
                    let it = items.last_mut().unwrap();
                    if it.value.is_some() {
                        items.push(Item::start(vec![st]));
                    } else if let Some(sep) = it.sep.as_mut() {
                        sep.push(st);
                    } else {
                        if is_comment_indented && n_items >= 2 {
                            let has_end = items[n_items - 2]
                                .value
                                .as_deref_mut()
                                .and_then(|v| v.end_vec())
                                .is_some();
                            if has_end {
                                let it_start = items.pop().unwrap().start;
                                let end = items[n_items - 2]
                                    .value
                                    .as_deref_mut()
                                    .unwrap()
                                    .end_vec()
                                    .unwrap();
                                end.extend(it_start);
                                end.push(st);
                                return;
                            }
                        }
                        let it = items.last_mut().unwrap();
                        it.start.push(st);
                    }
                    return;
                }
                _ => {}
            }
        }
        let map_indent = match self.stack.last().unwrap() {
            Token::BlockMap { indent, .. } => *indent,
            _ => unreachable!(),
        };
        if self_indent >= map_indent {
            let on_key_line = self.on_key_line;
            let at_map_indent = !on_key_line && self_indent == map_indent;
            let offset = self.offset;
            let Token::BlockMap { items, .. } = self.top() else {
                unreachable!()
            };
            let it = items.last_mut().unwrap();
            let at_next_item =
                at_map_indent && (it.sep.is_some() || it.explicit_key) && ty != Ty::SeqItemInd;
            let mut start: Vec<SourceToken> = Vec::new();
            if let (true, Some(sep), None) = (at_next_item, it.sep.as_mut(), it.value.as_ref()) {
                let mut nl: Vec<usize> = Vec::new();
                for (i, s) in sep.iter().enumerate() {
                    match s.ty {
                        Ty::Newline => nl.push(i),
                        Ty::Space => {}
                        Ty::Comment => {
                            if s.indent > map_indent {
                                nl.clear();
                            }
                        }
                        _ => nl.clear(),
                    }
                }
                if nl.len() >= 2 {
                    start = sep.split_off(nl[1]);
                }
            }
            match ty {
                Ty::Anchor | Ty::Tag => {
                    if at_next_item || it.value.is_some() {
                        start.push(st);
                        items.push(Item::start(start));
                        self.on_key_line = true;
                    } else if let Some(sep) = it.sep.as_mut() {
                        sep.push(st);
                    } else {
                        it.start.push(st);
                    }
                    return;
                }
                Ty::ExplicitKeyInd => {
                    if it.sep.is_none() && !it.explicit_key {
                        it.start.push(st);
                        it.explicit_key = true;
                    } else if at_next_item || it.value.is_some() {
                        start.push(st);
                        items.push(Item {
                            start,
                            explicit_key: true,
                            ..Item::default()
                        });
                    } else {
                        self.stack.push(Token::BlockMap {
                            offset,
                            indent: self_indent,
                            items: vec![Item {
                                start: vec![st],
                                explicit_key: true,
                                ..Item::default()
                            }],
                        });
                    }
                    self.on_key_line = true;
                    return;
                }
                Ty::MapValueInd => {
                    let mut push: Option<Token> = None;
                    if it.explicit_key {
                        if it.sep.is_none() {
                            if includes(&it.start, Ty::Newline) {
                                it.key = Some(None);
                                it.sep = Some(vec![st]);
                            } else {
                                let start = first_key_start_props(Some(&mut it.start));
                                push = Some(Token::BlockMap {
                                    offset,
                                    indent: self_indent,
                                    items: vec![Item {
                                        start,
                                        key: Some(None),
                                        sep: Some(vec![st]),
                                        ..Item::default()
                                    }],
                                });
                            }
                        } else if it.value.is_some() {
                            items.push(Item {
                                key: Some(None),
                                sep: Some(vec![st]),
                                ..Item::default()
                            });
                        } else if includes(it.sep.as_ref().unwrap(), Ty::MapValueInd) {
                            push = Some(Token::BlockMap {
                                offset,
                                indent: self_indent,
                                items: vec![Item {
                                    start,
                                    key: Some(None),
                                    sep: Some(vec![st]),
                                    ..Item::default()
                                }],
                            });
                        } else if is_flow_token(it.key_token())
                            && !includes(it.sep.as_ref().unwrap(), Ty::Newline)
                        {
                            let start = first_key_start_props(Some(&mut it.start));
                            let key = it.key.take().unwrap();
                            let mut sep = it.sep.take().unwrap();
                            sep.push(st);
                            push = Some(Token::BlockMap {
                                offset,
                                indent: self_indent,
                                items: vec![Item {
                                    start,
                                    key: Some(key),
                                    sep: Some(sep),
                                    ..Item::default()
                                }],
                            });
                        } else if !start.is_empty() {
                            let sep = it.sep.as_mut().unwrap();
                            sep.extend(start);
                            sep.push(st);
                        } else {
                            it.sep.as_mut().unwrap().push(st);
                        }
                    } else if it.sep.is_none() {
                        it.key = Some(None);
                        it.sep = Some(vec![st]);
                    } else if it.value.is_some() || at_next_item {
                        items.push(Item {
                            start,
                            key: Some(None),
                            sep: Some(vec![st]),
                            ..Item::default()
                        });
                    } else if includes(it.sep.as_ref().unwrap(), Ty::MapValueInd) {
                        push = Some(Token::BlockMap {
                            offset,
                            indent: self_indent,
                            items: vec![Item {
                                key: Some(None),
                                sep: Some(vec![st]),
                                ..Item::default()
                            }],
                        });
                    } else {
                        it.sep.as_mut().unwrap().push(st);
                    }
                    if let Some(p) = push {
                        self.stack.push(p);
                    }
                    self.on_key_line = true;
                    return;
                }
                Ty::Alias | Ty::Scalar | Ty::SingleQuotedScalar | Ty::DoubleQuotedScalar => {
                    let fs = self.flow_scalar(ty);
                    let Token::BlockMap { items, .. } = self.top() else {
                        unreachable!()
                    };
                    let it = items.last_mut().unwrap();
                    if at_next_item || it.value.is_some() {
                        items.push(Item {
                            start,
                            key: Some(Some(Box::new(fs))),
                            sep: Some(Vec::new()),
                            ..Item::default()
                        });
                        self.on_key_line = true;
                    } else if it.sep.is_some() {
                        self.stack.push(fs);
                    } else {
                        it.key = Some(Some(Box::new(fs)));
                        it.sep = Some(Vec::new());
                        self.on_key_line = true;
                    }
                    return;
                }
                _ => {
                    let n = self.stack.len() - 1;
                    if let Some(bv) = self.start_block_value(n) {
                        let Token::BlockMap { items, .. } = &mut self.stack[n] else {
                            unreachable!()
                        };
                        let it = items.last_mut().unwrap();
                        if matches!(bv, Token::BlockSeq { .. }) {
                            if !it.explicit_key
                                && it.sep.as_ref().is_some_and(|s| !includes(s, Ty::Newline))
                            {
                                let err = Token::Error {
                                    offset: self.offset,
                                    message: "Unexpected block-seq-ind on same line with key"
                                        .into(),
                                    source: self.source,
                                };
                                self.pop(Some(err));
                                return;
                            }
                        } else if at_map_indent {
                            items.push(Item::start(start));
                        }
                        self.stack.push(bv);
                        return;
                    }
                }
            }
        }
        self.pop(None);
        self.step();
    }

    fn block_sequence(&mut self) {
        let st = self.source_token();
        let ty = self.ty();
        let self_indent = self.indent;
        let (seq_indent, is_comment_indented) = {
            let Token::BlockSeq { indent, items, .. } = self.stack.last().unwrap() else {
                unreachable!()
            };
            (
                *indent,
                self.at_indented_comment(&items.last().unwrap().start, *indent),
            )
        };
        let Token::BlockSeq { items, .. } = self.top() else {
            unreachable!()
        };
        let n_items = items.len();
        match ty {
            Ty::Newline => {
                let it = items.last_mut().unwrap();
                if let Some(v) = it.value.as_deref_mut() {
                    let last_is_comment = v
                        .end_vec()
                        .and_then(|e| e.last())
                        .is_some_and(|l| l.ty == Ty::Comment);
                    if last_is_comment {
                        v.end_vec().unwrap().push(st);
                    } else {
                        items.push(Item::start(vec![st]));
                    }
                } else {
                    it.start.push(st);
                }
                return;
            }
            Ty::Space | Ty::Comment => {
                let it = items.last_mut().unwrap();
                if it.value.is_some() {
                    items.push(Item::start(vec![st]));
                } else {
                    if is_comment_indented && n_items >= 2 {
                        let has_end = items[n_items - 2]
                            .value
                            .as_deref_mut()
                            .and_then(|v| v.end_vec())
                            .is_some();
                        if has_end {
                            let it_start = items.pop().unwrap().start;
                            let end = items[n_items - 2]
                                .value
                                .as_deref_mut()
                                .unwrap()
                                .end_vec()
                                .unwrap();
                            end.extend(it_start);
                            end.push(st);
                            return;
                        }
                    }
                    items.last_mut().unwrap().start.push(st);
                }
                return;
            }
            Ty::Anchor | Ty::Tag => {
                let it = items.last_mut().unwrap();
                if !(it.value.is_some() || self_indent <= seq_indent) {
                    it.start.push(st);
                    return;
                }
            }
            Ty::SeqItemInd if self_indent == seq_indent => {
                let it = items.last_mut().unwrap();
                if it.value.is_some() || includes(&it.start, Ty::SeqItemInd) {
                    items.push(Item::start(vec![st]));
                } else {
                    it.start.push(st);
                }
                return;
            }
            _ => {}
        }
        if self_indent > seq_indent {
            let n = self.stack.len() - 1;
            if let Some(bv) = self.start_block_value(n) {
                self.stack.push(bv);
                return;
            }
        }
        self.pop(None);
        self.step();
    }

    fn flow_collection(&mut self) {
        let st = self.source_token();
        let ty = self.ty();
        if ty == Ty::FlowErrorEnd {
            loop {
                self.pop(None);
                if !matches!(self.stack.last(), Some(Token::FlowCollection { .. })) {
                    break;
                }
            }
            return;
        }
        let Token::FlowCollection {
            items,
            end,
            indent: fc_indent,
            ..
        } = self.top()
        else {
            unreachable!()
        };
        let fc_indent = *fc_indent;
        if end.is_empty() {
            match ty {
                Ty::Comma | Ty::ExplicitKeyInd => {
                    match items.last_mut() {
                        Some(it) if it.sep.is_none() => it.start.push(st),
                        _ => items.push(Item::start(vec![st])),
                    }
                    return;
                }
                Ty::MapValueInd => {
                    match items.last_mut() {
                        Some(it) if it.value.is_none() => {
                            if let Some(sep) = it.sep.as_mut() {
                                sep.push(st);
                            } else {
                                it.key = Some(None);
                                it.sep = Some(vec![st]);
                            }
                        }
                        _ => items.push(Item {
                            key: Some(None),
                            sep: Some(vec![st]),
                            ..Item::default()
                        }),
                    }
                    return;
                }
                Ty::Space | Ty::Comment | Ty::Newline | Ty::Anchor | Ty::Tag => {
                    match items.last_mut() {
                        Some(it) if it.value.is_none() => {
                            if let Some(sep) = it.sep.as_mut() {
                                sep.push(st);
                            } else {
                                it.start.push(st);
                            }
                        }
                        _ => items.push(Item::start(vec![st])),
                    }
                    return;
                }
                Ty::Alias | Ty::Scalar | Ty::SingleQuotedScalar | Ty::DoubleQuotedScalar => {
                    let fs = self.flow_scalar(ty);
                    let Token::FlowCollection { items, .. } = self.top() else {
                        unreachable!()
                    };
                    match items.last_mut() {
                        Some(it) if it.value.is_none() => {
                            if it.sep.is_some() {
                                self.stack.push(fs);
                            } else {
                                it.key = Some(Some(Box::new(fs)));
                                it.sep = Some(Vec::new());
                            }
                        }
                        _ => items.push(Item {
                            key: Some(Some(Box::new(fs))),
                            sep: Some(Vec::new()),
                            ..Item::default()
                        }),
                    }
                    return;
                }
                Ty::FlowMapEnd | Ty::FlowSeqEnd => {
                    end.push(st);
                    return;
                }
                _ => {}
            }
            let n = self.stack.len() - 1;
            match self.start_block_value(n) {
                Some(bv) => self.stack.push(bv),
                None => {
                    self.pop(None);
                    self.step();
                }
            }
        } else {
            let n = self.stack.len();
            let parent = &self.stack[n - 2];
            let parent_is_map = matches!(parent, Token::BlockMap { .. });
            let pop_step = match parent {
                Token::BlockMap { indent, items, .. } => {
                    (ty == Ty::MapValueInd && *indent == fc_indent)
                        || (ty == Ty::Newline && items.last().unwrap().sep.is_none())
                }
                _ => false,
            };
            let _ = parent_is_map;
            if pop_step {
                self.pop(None);
                self.step();
            } else if ty == Ty::MapValueInd && !matches!(parent, Token::FlowCollection { .. }) {
                let start = first_key_start_props(prev_props(&mut self.stack[n - 2]));
                let mut fc = self.stack.pop().unwrap();
                fix_flow_seq_items(&mut fc);
                let Token::FlowCollection {
                    end,
                    offset,
                    indent,
                    ..
                } = &mut fc
                else {
                    unreachable!()
                };
                let (offset, indent) = (*offset, *indent);
                let mut sep = if end.len() > 1 {
                    end.split_off(1)
                } else {
                    Vec::new()
                };
                sep.push(st);
                self.on_key_line = true;
                self.stack.push(Token::BlockMap {
                    offset,
                    indent,
                    items: vec![Item {
                        start,
                        key: Some(Some(Box::new(fc))),
                        sep: Some(sep),
                        ..Item::default()
                    }],
                });
            } else {
                self.line_end();
            }
        }
    }

    fn flow_scalar(&mut self, ty: Ty) -> Token {
        let text = self.source.text(self.buf);
        let offs: Vec<usize> = text
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == 0x0A)
            .map(|(i, _)| self.offset + i + 1)
            .collect();
        for o in offs {
            self.on_new_line(o);
        }
        Token::FlowScalar {
            ty,
            offset: self.offset,
            indent: self.indent,
            source: self.source,
            end: None,
        }
    }

    /// startBlockValue(parent) where parent is stack[parent_ix].
    fn start_block_value(&mut self, parent_ix: usize) -> Option<Token> {
        let ty = self.ty();
        match ty {
            Ty::Alias | Ty::Scalar | Ty::SingleQuotedScalar | Ty::DoubleQuotedScalar => {
                Some(self.flow_scalar(ty))
            }
            Ty::BlockScalarHeader => Some(Token::BlockScalar {
                offset: self.offset,
                indent: self.indent,
                props: vec![Token::Source(self.source_token())],
                source: Src::Buf(0, 0),
            }),
            Ty::FlowMapStart | Ty::FlowSeqStart => Some(Token::FlowCollection {
                offset: self.offset,
                indent: self.indent,
                start: self.source_token(),
                items: Vec::new(),
                end: Vec::new(),
            }),
            Ty::SeqItemInd => Some(Token::BlockSeq {
                offset: self.offset,
                indent: self.indent,
                items: vec![Item::start(vec![self.source_token()])],
            }),
            Ty::ExplicitKeyInd => {
                self.on_key_line = true;
                let st = self.source_token();
                let mut start = first_key_start_props(prev_props(&mut self.stack[parent_ix]));
                start.push(st);
                Some(Token::BlockMap {
                    offset: self.offset,
                    indent: self.indent,
                    items: vec![Item {
                        start,
                        explicit_key: true,
                        ..Item::default()
                    }],
                })
            }
            Ty::MapValueInd => {
                self.on_key_line = true;
                let st = self.source_token();
                let start = first_key_start_props(prev_props(&mut self.stack[parent_ix]));
                Some(Token::BlockMap {
                    offset: self.offset,
                    indent: self.indent,
                    items: vec![Item {
                        start,
                        key: Some(None),
                        sep: Some(vec![st]),
                        ..Item::default()
                    }],
                })
            }
            _ => None,
        }
    }

    fn at_indented_comment(&self, start: &[SourceToken], indent: usize) -> bool {
        if self.ty() != Ty::Comment || self.indent <= indent {
            return false;
        }
        start
            .iter()
            .all(|st| matches!(st.ty, Ty::Newline | Ty::Space))
    }

    fn document_end(&mut self) {
        if self.ty() != Ty::DocMode {
            let st = self.source_token();
            let is_nl = self.ty() == Ty::Newline;
            let Token::DocEnd { end, .. } = self.top() else {
                unreachable!()
            };
            end.get_or_insert_with(Vec::new).push(st);
            if is_nl {
                self.pop(None);
            }
        }
    }

    fn line_end(&mut self) {
        match self.ty() {
            Ty::Comma
            | Ty::DocStart
            | Ty::DocEnd
            | Ty::FlowSeqEnd
            | Ty::FlowMapEnd
            | Ty::MapValueInd => {
                self.pop(None);
                self.step();
            }
            ty => {
                if ty == Ty::Newline {
                    self.on_key_line = false;
                }
                let st = self.source_token();
                match self.top() {
                    Token::FlowCollection { end, .. } => end.push(st),
                    t => t.end_mut().unwrap().get_or_insert_with(Vec::new).push(st),
                }
                if ty == Ty::Newline {
                    self.pop(None);
                }
            }
        }
    }
}
