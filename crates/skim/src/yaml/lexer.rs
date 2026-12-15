//! Port of yaml 2.9.1 parse/lexer.js for complete input (atEnd), over UTF-16 code units.

/// A lexeme: a slice of the source, or one of the lexer's control tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    Buf(usize, usize),
    Sym(u16),
}

pub const BOM: u16 = 0xFEFF;
pub const DOCUMENT: u16 = 0x02;
pub const FLOW_END: u16 = 0x18;
pub const SCALAR: u16 = 0x1F;

static SYMS: [[u16; 1]; 4] = [[DOCUMENT], [FLOW_END], [SCALAR], [BOM]];

impl Src {
    pub fn text<'a>(&self, buf: &'a [u16]) -> &'a [u16] {
        match *self {
            Src::Buf(a, b) => &buf[a..b],
            Src::Sym(c) => match c {
                DOCUMENT => &SYMS[0],
                FLOW_END => &SYMS[1],
                SCALAR => &SYMS[2],
                _ => &SYMS[3],
            },
        }
    }

    pub fn len(&self) -> usize {
        match *self {
            Src::Buf(a, b) => b - a,
            Src::Sym(_) => 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn is_empty(ch: Option<u16>) -> bool {
    matches!(ch, None | Some(0x20 | 0x0A | 0x0D | 0x09))
}

fn is_hex(ch: Option<u16>) -> bool {
    matches!(ch, Some(c) if (c as u8 as u16 == c) && (c as u8).is_ascii_hexdigit())
}

fn is_tag_char(c: u16) -> bool {
    c < 128 && (c as u8 as char).is_ascii_alphanumeric()
        || matches!(
            c,
            0x2D | 0x23
                | 0x3B
                | 0x2F
                | 0x3F
                | 0x3A
                | 0x40
                | 0x26
                | 0x3D
                | 0x2B
                | 0x24
                | 0x5F
                | 0x2E
                | 0x21
                | 0x7E
                | 0x2A
                | 0x27
                | 0x28
                | 0x29
        )
}

fn is_flow_indicator(ch: Option<u16>) -> bool {
    matches!(ch, Some(0x2C | 0x5B | 0x5D | 0x7B | 0x7D))
}

fn is_not_anchor_char(ch: Option<u16>) -> bool {
    matches!(
        ch,
        None | Some(0x20 | 0x2C | 0x5B | 0x5D | 0x7B | 0x7D | 0x0A | 0x0D | 0x09)
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Stream,
    BlockStart,
    Doc,
    Flow,
}

pub struct Lexer<'a> {
    buf: &'a [u16],
    block_scalar_indent: i64,
    block_scalar_keep: bool,
    flow_key: bool,
    flow_level: usize,
    indent_next: i64,
    indent_value: i64,
    pos: usize,
    out: Vec<Src>,
}

const SP: u16 = 0x20;
const TAB: u16 = 0x09;
const LF: u16 = 0x0A;
const CR: u16 = 0x0D;

impl<'a> Lexer<'a> {
    /// All lexemes of a complete source.
    pub fn lex(buf: &'a [u16]) -> Vec<Src> {
        let mut l = Lexer {
            buf,
            block_scalar_indent: -1,
            block_scalar_keep: false,
            flow_key: false,
            flow_level: 0,
            indent_next: 0,
            indent_value: 0,
            pos: 0,
            out: Vec::new(),
        };
        let mut next = State::Stream;
        while l.pos < l.buf.len() {
            next = l.parse_next(next);
        }
        l.out
    }

    fn at(&self, i: usize) -> Option<u16> {
        self.buf.get(i).copied()
    }

    fn char_at(&self, n: usize) -> Option<u16> {
        self.at(self.pos + n)
    }

    fn index_of(&self, ch: u16, from: usize) -> Option<usize> {
        if from >= self.buf.len() {
            return None;
        }
        self.buf[from..]
            .iter()
            .position(|&c| c == ch)
            .map(|p| p + from)
    }

    fn at_line_end(&self) -> bool {
        let mut i = self.pos;
        let mut ch = self.at(i);
        while ch == Some(SP) || ch == Some(TAB) {
            i += 1;
            ch = self.at(i);
        }
        match ch {
            None | Some(0x23) | Some(LF) => true,
            Some(CR) => self.at(i + 1) == Some(LF),
            _ => false,
        }
    }

    fn continue_scalar(&self, offset: usize) -> Option<usize> {
        let mut ch = self.at(offset);
        if self.indent_next > 0 {
            let mut indent = 0usize;
            while ch == Some(SP) {
                indent += 1;
                ch = self.at(indent + offset);
            }
            if ch == Some(CR) {
                let next = self.at(indent + offset + 1);
                if next == Some(LF) {
                    return Some(offset + indent + 1);
                }
            }
            return if ch == Some(LF) || indent as i64 >= self.indent_next {
                Some(offset + indent)
            } else {
                None
            };
        }
        if ch == Some(0x2D) || ch == Some(0x2E) {
            let dt = &self.buf[offset.min(self.buf.len())..(offset + 3).min(self.buf.len())];
            if (dt == [0x2D, 0x2D, 0x2D] || dt == [0x2E, 0x2E, 0x2E])
                && is_empty(self.at(offset + 3))
            {
                return None;
            }
        }
        Some(offset)
    }

    /// The current line without its line break (CRLF aware), as String.prototype.substring bounds it.
    fn get_line(&self) -> (usize, usize) {
        let pos = self.pos.min(self.buf.len());
        match self.index_of(LF, pos) {
            None => (pos, self.buf.len()),
            Some(mut end) => {
                if end > 0 && self.at(end - 1) == Some(CR) {
                    end -= 1;
                }
                (pos.min(end), pos.max(end))
            }
        }
    }

    fn push_count(&mut self, n: usize) -> usize {
        if n > 0 {
            let end = (self.pos + n).min(self.buf.len());
            self.out.push(Src::Buf(self.pos, end));
            self.pos += n;
            return n;
        }
        0
    }

    fn push_to_index(&mut self, i: usize, allow_empty: bool) -> usize {
        let end = i.min(self.buf.len());
        if end > self.pos {
            let n = end - self.pos;
            self.out.push(Src::Buf(self.pos, end));
            self.pos += n;
            return n;
        } else if allow_empty {
            self.out.push(Src::Buf(self.pos, self.pos));
        }
        0
    }

    fn push_spaces(&mut self, allow_tabs: bool) -> usize {
        let mut i = self.pos;
        while let Some(c) = self.at(i) {
            if c == SP || (allow_tabs && c == TAB) {
                i += 1;
            } else {
                break;
            }
        }
        let n = i - self.pos;
        if n > 0 {
            self.out.push(Src::Buf(self.pos, i));
            self.pos = i;
        }
        n
    }

    fn push_until(&mut self, test: impl Fn(Option<u16>) -> bool) -> usize {
        let mut i = self.pos;
        while !test(self.at(i)) {
            i += 1;
        }
        self.push_to_index(i, false)
    }

    fn push_newline(&mut self) -> usize {
        match self.at(self.pos) {
            Some(LF) => self.push_count(1),
            Some(CR) if self.char_at(1) == Some(LF) => self.push_count(2),
            _ => 0,
        }
    }

    fn push_tag(&mut self) -> usize {
        if self.char_at(1) == Some(0x3C) {
            let mut i = self.pos + 2;
            let mut ch = self.at(i);
            while !is_empty(ch) && ch != Some(0x3E) {
                i += 1;
                ch = self.at(i);
            }
            self.push_to_index(if ch == Some(0x3E) { i + 1 } else { i }, false)
        } else {
            let mut i = self.pos + 1;
            let mut ch = self.at(i);
            while let Some(c) = ch {
                if is_tag_char(c) {
                    i += 1;
                    ch = self.at(i);
                } else if c == 0x25 && is_hex(self.at(i + 1)) && is_hex(self.at(i + 2)) {
                    i += 3;
                    ch = self.at(i);
                } else {
                    break;
                }
            }
            self.push_to_index(i, false)
        }
    }

    fn push_indicators(&mut self) -> usize {
        let mut n = 0;
        loop {
            match self.char_at(0) {
                Some(0x21) => {
                    n += self.push_tag();
                    n += self.push_spaces(true);
                }
                Some(0x26) => {
                    n += self.push_until(is_not_anchor_char);
                    n += self.push_spaces(true);
                }
                Some(0x2D | 0x3F | 0x3A) => {
                    let in_flow = self.flow_level > 0;
                    let ch1 = self.char_at(1);
                    if is_empty(ch1) || (in_flow && is_flow_indicator(ch1)) {
                        if !in_flow {
                            self.indent_next = self.indent_value + 1;
                        } else if self.flow_key {
                            self.flow_key = false;
                        }
                        n += self.push_count(1);
                        n += self.push_spaces(true);
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        n
    }

    fn parse_next(&mut self, next: State) -> State {
        match next {
            State::Stream => self.parse_stream(),
            State::BlockStart => self.parse_block_start(),
            State::Doc => self.parse_document(),
            State::Flow => self.parse_flow_collection(),
        }
    }

    fn parse_stream(&mut self) -> State {
        let (mut ls, le) = self.get_line();
        if self.at(ls) == Some(BOM) && ls < le {
            self.push_count(1);
            ls += 1;
        }
        let line = &self.buf[ls..le];
        if line.first() == Some(&0x25) {
            let mut dir_end = line.len();
            let mut cs = line.iter().position(|&c| c == 0x23);
            while let Some(c) = cs {
                let ch = if c > 0 {
                    line.get(c - 1).copied()
                } else {
                    None
                };
                if ch == Some(SP) || ch == Some(TAB) {
                    dir_end = c - 1;
                    break;
                }
                cs = line[c + 1..]
                    .iter()
                    .position(|&x| x == 0x23)
                    .map(|p| p + c + 1);
            }
            loop {
                let ch = if dir_end > 0 {
                    line.get(dir_end - 1).copied()
                } else {
                    None
                };
                if ch == Some(SP) || ch == Some(TAB) {
                    dir_end -= 1;
                } else {
                    break;
                }
            }
            let line_len = line.len();
            let n = self.push_count(dir_end) + self.push_spaces(true);
            self.push_count(line_len - n);
            self.push_newline();
            return State::Stream;
        }
        if self.at_line_end() {
            let line_len = le - ls;
            let sp = self.push_spaces(true);
            self.push_count(line_len - sp);
            self.push_newline();
            return State::Stream;
        }
        self.out.push(Src::Sym(DOCUMENT));
        self.parse_line_start()
    }

    fn parse_line_start(&mut self) -> State {
        let ch = self.char_at(0);
        if ch == Some(0x2D) || ch == Some(0x2E) {
            let s = &self.buf[self.pos..(self.pos + 3).min(self.buf.len())];
            if (s == [0x2D, 0x2D, 0x2D] || s == [0x2E, 0x2E, 0x2E]) && is_empty(self.char_at(3)) {
                let doc = s[0] == 0x2D;
                self.push_count(3);
                self.indent_value = 0;
                self.indent_next = 0;
                return if doc { State::Doc } else { State::Stream };
            }
        }
        self.indent_value = self.push_spaces(false) as i64;
        if self.indent_next > self.indent_value && !is_empty(self.char_at(1)) {
            self.indent_next = self.indent_value;
        }
        self.parse_block_start()
    }

    fn parse_block_start(&mut self) -> State {
        let ch0 = self.char_at(0);
        let ch1 = self.char_at(1);
        if matches!(ch0, Some(0x2D | 0x3F | 0x3A)) && is_empty(ch1) {
            let n = self.push_count(1) + self.push_spaces(true);
            self.indent_next = self.indent_value + 1;
            self.indent_value += n as i64;
            return State::BlockStart;
        }
        State::Doc
    }

    fn parse_document(&mut self) -> State {
        self.push_spaces(true);
        let (ls, le) = self.get_line();
        let mut n = self.push_indicators();
        let ch = if ls + n < le {
            Some(self.buf[ls + n])
        } else {
            None
        };
        match ch {
            Some(0x23) => {
                self.push_count(le - ls - n);
                self.push_newline();
                self.parse_line_start()
            }
            None => {
                self.push_newline();
                self.parse_line_start()
            }
            Some(0x7B | 0x5B) => {
                self.push_count(1);
                self.flow_key = false;
                self.flow_level = 1;
                State::Flow
            }
            Some(0x7D | 0x5D) => {
                self.push_count(1);
                State::Doc
            }
            Some(0x2A) => {
                self.push_until(is_not_anchor_char);
                State::Doc
            }
            Some(0x22 | 0x27) => self.parse_quoted_scalar(),
            Some(0x7C | 0x3E) => {
                n += self.parse_block_scalar_header();
                n += self.push_spaces(true);
                self.push_count((le - ls).saturating_sub(n));
                self.push_newline();
                self.parse_block_scalar()
            }
            _ => self.parse_plain_scalar(),
        }
    }

    fn parse_flow_collection(&mut self) -> State {
        let mut indent: i64 = -1;
        loop {
            let nl = self.push_newline();
            let mut sp;
            if nl > 0 {
                sp = self.push_spaces(false);
                indent = sp as i64;
                self.indent_value = indent;
            } else {
                sp = 0;
            }
            sp += self.push_spaces(true);
            if nl + sp == 0 {
                break;
            }
        }
        let (ls, le) = self.get_line();
        let line = &self.buf[ls..le];
        let starts = |p: &[u16]| line.starts_with(p);
        if (indent != -1 && indent < self.indent_next && line.first() != Some(&0x23))
            || (indent == 0
                && (starts(&[0x2D, 0x2D, 0x2D]) || starts(&[0x2E, 0x2E, 0x2E]))
                && is_empty(line.get(3).copied()))
        {
            let at_flow_end_marker = indent == self.indent_next - 1
                && self.flow_level == 1
                && matches!(line.first(), Some(0x5D | 0x7D));
            if !at_flow_end_marker {
                self.flow_level = 0;
                self.out.push(Src::Sym(FLOW_END));
                return self.parse_line_start();
            }
        }
        let mut n = 0;
        while ls + n < le && self.buf[ls + n] == 0x2C {
            n += self.push_count(1);
            n += self.push_spaces(true);
            self.flow_key = false;
        }
        n += self.push_indicators();
        let ch = if ls + n < le {
            Some(self.buf[ls + n])
        } else {
            None
        };
        match ch {
            None => State::Flow,
            Some(0x23) => {
                self.push_count(le - ls - n);
                State::Flow
            }
            Some(0x7B | 0x5B) => {
                self.push_count(1);
                self.flow_key = false;
                self.flow_level += 1;
                State::Flow
            }
            Some(0x7D | 0x5D) => {
                self.push_count(1);
                self.flow_key = true;
                self.flow_level -= 1;
                if self.flow_level > 0 {
                    State::Flow
                } else {
                    State::Doc
                }
            }
            Some(0x2A) => {
                self.push_until(is_not_anchor_char);
                State::Flow
            }
            Some(0x22 | 0x27) => {
                self.flow_key = true;
                self.parse_quoted_scalar()
            }
            Some(0x3A) => {
                let next = self.char_at(1);
                if self.flow_key || is_empty(next) || next == Some(0x2C) {
                    self.flow_key = false;
                    self.push_count(1);
                    self.push_spaces(true);
                    return State::Flow;
                }
                self.flow_key = false;
                self.parse_plain_scalar()
            }
            _ => {
                self.flow_key = false;
                self.parse_plain_scalar()
            }
        }
    }

    fn parse_quoted_scalar(&mut self) -> State {
        let quote = self.char_at(0).unwrap();
        let mut end = self.index_of(quote, self.pos + 1);
        if quote == 0x27 {
            while let Some(e) = end {
                if self.at(e + 1) == Some(0x27) {
                    end = self.index_of(0x27, e + 2);
                } else {
                    break;
                }
            }
        } else {
            while let Some(e) = end {
                let mut n = 0;
                while e > n && self.at(e - 1 - n) == Some(0x5C) {
                    n += 1;
                }
                if n % 2 == 0 {
                    break;
                }
                end = self.index_of(0x22, e + 1);
            }
        }
        // only newlines within the quotes
        let qb_end = end.unwrap_or(0);
        let idx_nl = |from: usize| -> Option<usize> {
            if from >= qb_end {
                None
            } else {
                self.buf[from..qb_end]
                    .iter()
                    .position(|&c| c == LF)
                    .map(|p| p + from)
            }
        };
        let mut nl = idx_nl(self.pos);
        if nl.is_some() {
            while let Some(n) = nl {
                match self.continue_scalar(n + 1) {
                    None => break,
                    Some(cs) => nl = idx_nl(cs),
                }
            }
            if let Some(n) = nl {
                let back = if n >= 1 && self.at(n - 1) == Some(CR) {
                    2
                } else {
                    1
                };
                end = Some(n.wrapping_sub(back));
            }
        }
        let end = end.unwrap_or(self.buf.len());
        self.push_to_index(end.wrapping_add(1), false);
        if self.flow_level > 0 {
            State::Flow
        } else {
            State::Doc
        }
    }

    fn parse_block_scalar_header(&mut self) -> usize {
        self.block_scalar_indent = -1;
        self.block_scalar_keep = false;
        let mut i = self.pos;
        loop {
            i += 1;
            let ch = self.at(i);
            match ch {
                Some(0x2B) => self.block_scalar_keep = true,
                Some(c) if c > 0x30 && c <= 0x39 => {
                    self.block_scalar_indent = (c - 0x30) as i64 - 1
                }
                Some(0x2D) => {}
                _ => break,
            }
        }
        self.push_until(|ch| is_empty(ch) || ch == Some(0x23))
    }

    fn parse_block_scalar(&mut self) -> State {
        let mut nl: i64 = self.pos as i64 - 1;
        let mut indent: i64 = 0;
        let mut i = self.pos;
        let mut ch;
        loop {
            ch = self.at(i);
            match ch {
                None => break,
                Some(SP) => indent += 1,
                Some(LF) => {
                    nl = i as i64;
                    indent = 0;
                }
                Some(CR) if self.at(i + 1) == Some(LF) => {}
                _ => break,
            }
            i += 1;
        }
        if indent >= self.indent_next {
            if self.block_scalar_indent == -1 {
                self.indent_next = indent;
            } else {
                self.indent_next = self.block_scalar_indent
                    + if self.indent_next == 0 {
                        1
                    } else {
                        self.indent_next
                    };
            }
            loop {
                match self.continue_scalar((nl + 1) as usize) {
                    None => break,
                    Some(cs) => match self.index_of(LF, cs) {
                        Some(n) => nl = n as i64,
                        None => {
                            nl = -1;
                            break;
                        }
                    },
                }
            }
            if nl == -1 {
                nl = self.buf.len() as i64;
            }
        }
        // trailing insufficiently indented tabs are invalid; include them so the composer reports them
        let mut i = (nl + 1) as usize;
        let mut ch = self.at(i);
        while ch == Some(SP) {
            i += 1;
            ch = self.at(i);
        }
        if ch == Some(TAB) {
            while matches!(ch, Some(TAB | SP | CR | LF)) {
                i += 1;
                ch = self.at(i);
            }
            nl = i as i64 - 1;
        } else if !self.block_scalar_keep {
            loop {
                let mut i = nl - 1;
                let mut ch = if i >= 0 { self.at(i as usize) } else { None };
                if ch == Some(CR) {
                    i -= 1;
                    ch = if i >= 0 { self.at(i as usize) } else { None };
                }
                let last_char = i;
                while ch == Some(SP) {
                    i -= 1;
                    ch = if i >= 0 { self.at(i as usize) } else { None };
                }
                if ch == Some(LF) && i >= self.pos as i64 && i + 1 + indent > last_char {
                    nl = i;
                } else {
                    break;
                }
            }
        }
        self.out.push(Src::Sym(SCALAR));
        self.push_to_index((nl + 1) as usize, true);
        self.parse_line_start()
    }

    fn parse_plain_scalar(&mut self) -> State {
        let in_flow = self.flow_level > 0;
        let mut end: i64 = self.pos as i64 - 1;
        let mut i: i64 = self.pos as i64 - 1;
        loop {
            i += 1;
            let Some(mut ch) = self.at(i as usize) else {
                break;
            };
            if ch == 0x3A {
                let next = self.at(i as usize + 1);
                if is_empty(next) || (in_flow && is_flow_indicator(next)) {
                    break;
                }
                end = i;
            } else if is_empty(Some(ch)) {
                let mut next = self.at(i as usize + 1);
                if ch == CR {
                    if next == Some(LF) {
                        i += 1;
                        ch = LF;
                        next = self.at(i as usize + 1);
                    } else {
                        end = i;
                    }
                }
                if next == Some(0x23) || (in_flow && is_flow_indicator(next)) {
                    break;
                }
                if ch == LF {
                    match self.continue_scalar(i as usize + 1) {
                        None => break,
                        Some(cs) => i = i.max(cs as i64 - 2),
                    }
                }
            } else {
                if in_flow && is_flow_indicator(Some(ch)) {
                    break;
                }
                end = i;
            }
        }
        self.out.push(Src::Sym(SCALAR));
        self.push_to_index((end + 1) as usize, true);
        if in_flow { State::Flow } else { State::Doc }
    }
}
