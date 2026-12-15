//! yaml 2.9.1 compose/*: CST tokens to Documents.

use super::cst::{Item as CItem, SourceToken, Token, Ty};
use super::errors::{Severity, YamlError};
use super::lexer::Src;
use super::node::*;
use super::scalar::{
    ErrAt, resolve_block_scalar, resolve_end, resolve_flow_scalar, tok_pos, token_pos,
};
use super::tags::{self, CollTag, Default as TDef, ScalarTag, Tag, TagEntry};
use crate::js;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub unique_keys: bool,
}

impl std::default::Default for Options {
    fn default() -> Self {
        Options { unique_keys: true }
    }
}

const STRICT: bool = true;

#[derive(Default)]
pub struct Errs {
    pub errors: Vec<YamlError>,
    pub warnings: Vec<YamlError>,
}

impl Errs {
    pub fn push(&mut self, at: ErrAt, code: &'static str, message: String, warning: bool) {
        let pos = match at {
            ErrAt::At(n) => [n, n + 1],
            ErrAt::Range(a, b) => [a, b],
        };
        let e = YamlError {
            severity: if warning {
                Severity::Warning
            } else {
                Severity::Error
            },
            code,
            message,
            pos,
        };
        if warning {
            self.warnings.push(e);
        } else {
            self.errors.push(e);
        }
    }
}

fn range_at(r: Range) -> ErrAt {
    ErrAt::Range(r[0], r[1])
}

/// The token after the props, as resolveProps inspects it.
#[derive(Clone, Copy)]
struct Next {
    ty: &'static str,
    offset: usize,
    empty_scalar: bool,
}

fn next_of_token(t: Option<&Token>, buf: &[u16]) -> Option<Next> {
    t.map(|t| Next { ty: t.type_name(), offset: t.offset(), empty_scalar: matches!(t, Token::FlowScalar { ty: Ty::Scalar, source, .. } if source.text(buf).is_empty()) })
}

fn next_of_source(t: Option<&SourceToken>) -> Option<Next> {
    t.map(|t| Next {
        ty: t.ty.name(),
        offset: t.offset,
        empty_scalar: false,
    })
}

#[derive(Clone, Default)]
struct Props {
    comma: Option<SourceToken>,
    found: Option<SourceToken>,
    space_before: bool,
    comment: String,
    has_newline: bool,
    anchor: Option<SourceToken>,
    tag: Option<SourceToken>,
    newline_after_prop: Option<SourceToken>,
    end: usize,
    start: usize,
}

pub struct Composer<'a> {
    buf: &'a [u16],
    opts: Options,
    pub errs: Errs,
    // Directives state of the stream
    yaml_version: &'static str,
    yaml_explicit: bool,
    tag_handles: Vec<(String, String)>,
    at_next_document: bool,
    at_directives: bool,
    prelude_nonempty: bool,
}

/// Per-document compose state.
struct Ctx {
    at_key: bool,
    at_root: bool,
    schema: SchemaName,
    tags: Vec<TagEntry>,
    handles: Vec<(String, String)>,
}

fn default_handles() -> Vec<(String, String)> {
    vec![("!!".into(), "tag:yaml.org,2002:".into())]
}

impl<'a> Composer<'a> {
    pub fn new(buf: &'a [u16], opts: Options) -> Self {
        Composer {
            buf,
            opts,
            errs: Errs::default(),
            yaml_version: "1.2",
            yaml_explicit: false,
            tag_handles: default_handles(),
            at_next_document: false,
            at_directives: false,
            prelude_nonempty: false,
        }
    }

    fn text(&self, s: Src) -> String {
        String::from_utf16_lossy(s.text(self.buf))
    }

    /// Composes every document of the token stream; with `force_doc`, an empty stream yields one empty document.
    /// `max_docs` stops after that many documents were yielded (parseDocument stops at the second).
    pub fn compose(
        &mut self,
        tokens: Vec<Token>,
        force_doc: bool,
        end_offset: usize,
        max_docs: usize,
    ) -> Vec<Document> {
        let mut out: Vec<Document> = Vec::new();
        let mut cur: Option<Document> = None;
        for token in tokens {
            match token {
                Token::Directive { offset, source } => {
                    let line = self.text(source);
                    let len = source.len();
                    self.add_directive(&line, offset, len);
                    self.prelude_nonempty = true;
                    self.at_directives = true;
                }
                Token::Document {
                    offset,
                    start,
                    value,
                    end,
                } => {
                    let mut doc =
                        self.compose_doc(offset, &start, value.as_deref(), end.as_deref());
                    if self.at_directives && !doc.doc_start {
                        let len = token_len(&Token::Document {
                            offset,
                            start: Vec::new(),
                            value: None,
                            end: None,
                        });
                        self.errs.push(
                            ErrAt::Range(offset, offset + len),
                            "MISSING_CHAR",
                            "Missing directives-end/doc-start indicator line".into(),
                            false,
                        );
                    }
                    self.decorate(&mut doc, false);
                    if let Some(prev) = cur.take() {
                        out.push(prev);
                        if out.len() >= max_docs {
                            return out;
                        }
                    }
                    cur = Some(doc);
                    self.at_directives = false;
                }
                Token::Source(st) => match st.ty {
                    Ty::ByteOrderMark | Ty::Space => {}
                    Ty::Comment | Ty::Newline => self.prelude_nonempty = true,
                    _ => self.errs.push(
                        tok_pos(&st),
                        "UNEXPECTED_TOKEN",
                        format!("Unsupported token {}", st.ty.name()),
                        false,
                    ),
                },
                Token::Error {
                    offset,
                    message,
                    source,
                } => {
                    let msg = if source.is_empty() {
                        message
                    } else {
                        format!("{message}: {}", js::quote(&self.text(source)))
                    };
                    let e = YamlError {
                        severity: Severity::Error,
                        code: "UNEXPECTED_TOKEN",
                        message: msg,
                        pos: [offset, offset + source.len()],
                    };
                    let e = YamlError {
                        pos: [
                            offset,
                            offset + if source.is_empty() { 0 } else { source.len() },
                        ],
                        ..e
                    };
                    match cur.as_mut() {
                        Some(d) if !self.at_directives => d.errors.push(e),
                        _ => self.errs.errors.push(e),
                    }
                }
                Token::DocEnd {
                    offset,
                    source,
                    end,
                } => {
                    let Some(doc) = cur.as_mut() else {
                        self.errs.push(
                            ErrAt::Range(offset, offset + source.len()),
                            "UNEXPECTED_TOKEN",
                            "Unexpected doc-end without preceding document".into(),
                            false,
                        );
                        continue;
                    };
                    doc.doc_end = true;
                    let (comment, eoff) = resolve_end(
                        end.as_deref(),
                        offset + source.len(),
                        STRICT,
                        self.buf,
                        &mut |at, code, msg| self.errs.push(at, code, msg, false),
                    );
                    let mut doc = cur.take().unwrap();
                    self.decorate(&mut doc, true);
                    if !comment.is_empty() {
                        doc.comment = Some(match doc.comment.take() {
                            Some(dc) if !dc.is_empty() => format!("{dc}\n{comment}"),
                            _ => comment,
                        });
                    }
                    doc.range[2] = eoff;
                    cur = Some(doc);
                }
                other => {
                    let at = token_pos(&other, self.buf);
                    self.errs.push(
                        at,
                        "UNEXPECTED_TOKEN",
                        format!("Unsupported token {}", other.type_name()),
                        false,
                    );
                }
            }
        }
        if let Some(mut doc) = cur.take() {
            self.decorate(&mut doc, true);
            out.push(doc);
        } else if force_doc {
            let mut doc = self.new_document();
            if self.at_directives {
                self.errs.push(
                    ErrAt::At(end_offset),
                    "MISSING_CHAR",
                    "Missing directives-end indicator line".into(),
                    false,
                );
            }
            doc.range = [0, end_offset, end_offset];
            self.decorate(&mut doc, false);
            out.push(doc);
        }
        out
    }

    fn decorate(&mut self, doc: &mut Document, after_doc: bool) {
        let errs = std::mem::take(&mut self.errs);
        if after_doc {
            doc.errors.extend(errs.errors);
            doc.warnings.extend(errs.warnings);
        } else {
            doc.errors = errs.errors;
            doc.warnings = errs.warnings;
        }
        self.prelude_nonempty = false;
    }

    fn add_directive(&mut self, line: &str, offset: usize, len: usize) {
        if self.at_next_document {
            self.yaml_explicit = false;
            self.yaml_version = "1.1";
            self.tag_handles = default_handles();
            self.at_next_document = false;
        }
        let err = |rel: usize, msg: String, warning: bool, errs: &mut Errs| {
            errs.push(
                ErrAt::Range(offset + rel, offset + len),
                "BAD_DIRECTIVE",
                msg,
                warning,
            )
        };
        let trimmed = js_trim(line);
        let mut parts: Vec<&str> = split_ws(trimmed);
        let name = if parts.is_empty() {
            String::new()
        } else {
            parts.remove(0).to_string()
        };
        match name.as_str() {
            "%TAG" => {
                if parts.len() != 2 {
                    err(
                        0,
                        "%TAG directive should contain exactly two parts".into(),
                        false,
                        &mut self.errs,
                    );
                    if parts.len() < 2 {
                        return;
                    }
                }
                let (h, p) = (parts[0].to_string(), parts[1].to_string());
                match self.tag_handles.iter_mut().find(|(k, _)| *k == h) {
                    Some(e) => e.1 = p,
                    None => self.tag_handles.push((h, p)),
                }
            }
            "%YAML" => {
                self.yaml_explicit = true;
                if parts.len() != 1 {
                    err(
                        0,
                        "%YAML directive should contain exactly one part".into(),
                        false,
                        &mut self.errs,
                    );
                    return;
                }
                let v = parts[0];
                if v == "1.1" || v == "1.2" {
                    self.yaml_version = if v == "1.1" { "1.1" } else { "1.2" };
                } else {
                    let b = v.as_bytes();
                    let dot = v.find('.');
                    let valid = dot.is_some_and(|d| {
                        d > 0
                            && d + 1 < b.len()
                            && b[..d].iter().all(u8::is_ascii_digit)
                            && b[d + 1..].iter().all(u8::is_ascii_digit)
                    });
                    err(
                        6,
                        format!("Unsupported YAML version {v}"),
                        valid,
                        &mut self.errs,
                    );
                }
            }
            _ => err(0, format!("Unknown directive {name}"), true, &mut self.errs),
        }
    }

    /// Directives.atDocument() plus Document's constructor and setSchema.
    fn new_document(&mut self) -> Document {
        let (version, explicit, handles) = (
            self.yaml_version,
            self.yaml_explicit,
            self.tag_handles.clone(),
        );
        match self.yaml_version {
            "1.1" => self.at_next_document = true,
            _ => {
                self.at_next_document = false;
                self.yaml_explicit = false;
                self.yaml_version = "1.2";
                self.tag_handles = default_handles();
            }
        }
        let version = if explicit { version } else { "1.2" };
        let schema = if version == "1.1" {
            SchemaName::Yaml11
        } else {
            SchemaName::Core
        };
        Document {
            contents: None,
            range: [0, 0, 0],
            errors: Vec::new(),
            warnings: Vec::new(),
            schema,
            pushed_tags: Vec::new(),
            tag_handles: handles,
            comment: None,
            comment_before: None,
            doc_start: false,
            doc_end: false,
            unique_keys: self.opts.unique_keys,
        }
    }

    fn compose_doc(
        &mut self,
        offset: usize,
        start: &[SourceToken],
        value: Option<&Token>,
        end: Option<&[SourceToken]>,
    ) -> Document {
        let mut doc = self.new_document();
        let mut ctx = Ctx {
            at_key: false,
            at_root: true,
            schema: doc.schema,
            tags: tags::schema_tags(doc.schema),
            handles: doc.tag_handles.clone(),
        };
        let next =
            next_of_token(value, self.buf).or_else(|| next_of_source(end.and_then(|e| e.first())));
        let props = self.resolve_props(start, None, Ty::DocStart, next, offset, 0, true);
        if props.found.is_some() {
            doc.doc_start = true;
            if matches!(value, Some(Token::BlockMap { .. } | Token::BlockSeq { .. }))
                && !props.has_newline
            {
                self.errs.push(
                    ErrAt::At(props.end),
                    "MISSING_CHAR",
                    "Block collection cannot start on same line with directives-end marker".into(),
                    false,
                );
            }
        }
        let contents = match value {
            Some(v) => self.compose_node(&mut ctx, v, &props),
            None => self.compose_empty_node(&mut ctx, props.end, Some(start), &props),
        };
        let content_end = contents.range[2];
        let (comment, re_off) =
            resolve_end(end, content_end, false, self.buf, &mut |at, code, msg| {
                self.errs.push(at, code, msg, false)
            });
        if !comment.is_empty() {
            doc.comment = Some(comment);
        }
        doc.range = [offset, content_end, re_off];
        doc.contents = Some(contents);
        doc.pushed_tags = ctx
            .tags
            .iter()
            .skip(tags::schema_tags(doc.schema).len())
            .map(|t| t.tag.name())
            .collect();
        doc.number_nodes();
        doc
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_props(
        &mut self,
        tokens: &[SourceToken],
        flow: Option<&str>,
        indicator: Ty,
        next: Option<Next>,
        offset: usize,
        parent_indent: usize,
        start_on_newline: bool,
    ) -> Props {
        let mut p = Props::default();
        let mut at_newline = start_on_newline;
        let mut has_space = start_on_newline;
        let mut comment: Vec<u16> = Vec::new();
        let mut comment_sep: Vec<u16> = Vec::new();
        let mut req_space = false;
        let mut tab: Option<SourceToken> = None;
        let mut start: Option<usize> = None;
        for token in tokens {
            if req_space {
                if !matches!(token.ty, Ty::Space | Ty::Newline | Ty::Comma) {
                    self.errs.push(
                        ErrAt::At(token.offset),
                        "MISSING_CHAR",
                        "Tags and anchors must be separated from the next token by white space"
                            .into(),
                        false,
                    );
                }
                req_space = false;
            }
            if let Some(t) = tab.take()
                && at_newline
                && token.ty != Ty::Comment
                && token.ty != Ty::Newline
            {
                self.errs.push(
                    tok_pos(&t),
                    "TAB_AS_INDENT",
                    "Tabs are not allowed as indentation".into(),
                    false,
                );
            }
            let src = token.source.text(self.buf);
            match token.ty {
                Ty::Space => {
                    if flow.is_none()
                        && (indicator != Ty::DocStart
                            || next.map(|n| n.ty) != Some("flow-collection"))
                        && src.contains(&0x09)
                    {
                        tab = Some(token.clone());
                    }
                    has_space = true;
                }
                Ty::Comment => {
                    if !has_space {
                        self.errs.push(tok_pos(token), "MISSING_CHAR", "Comments must be separated from other tokens by white space characters".into(), false);
                    }
                    let cb: Vec<u16> = if src.len() > 1 {
                        src[1..].to_vec()
                    } else {
                        vec![0x20]
                    };
                    if comment.is_empty() {
                        comment = cb;
                    } else {
                        comment.extend(comment_sep.iter());
                        comment.extend(cb);
                    }
                    comment_sep.clear();
                    at_newline = false;
                }
                Ty::Newline => {
                    if at_newline {
                        if !comment.is_empty() {
                            comment.extend_from_slice(src);
                        } else if p.found.is_none() || indicator != Ty::SeqItemInd {
                            p.space_before = true;
                        }
                    } else {
                        comment_sep.extend_from_slice(src);
                    }
                    at_newline = true;
                    p.has_newline = true;
                    if p.anchor.is_some() || p.tag.is_some() {
                        p.newline_after_prop = Some(token.clone());
                    }
                    has_space = true;
                }
                Ty::Anchor => {
                    if p.anchor.is_some() {
                        self.errs.push(
                            tok_pos(token),
                            "MULTIPLE_ANCHORS",
                            "A node can have at most one anchor".into(),
                            false,
                        );
                    }
                    if src.last() == Some(&0x3A) {
                        self.errs.push(
                            ErrAt::At(token.offset + src.len() - 1),
                            "BAD_ALIAS",
                            "Anchor ending in : is ambiguous".into(),
                            true,
                        );
                    }
                    p.anchor = Some(token.clone());
                    start.get_or_insert(token.offset);
                    at_newline = false;
                    has_space = false;
                    req_space = true;
                }
                Ty::Tag => {
                    if p.tag.is_some() {
                        self.errs.push(
                            tok_pos(token),
                            "MULTIPLE_TAGS",
                            "A node can have at most one tag".into(),
                            false,
                        );
                    }
                    p.tag = Some(token.clone());
                    start.get_or_insert(token.offset);
                    at_newline = false;
                    has_space = false;
                    req_space = true;
                }
                t if t == indicator => {
                    if p.anchor.is_some() || p.tag.is_some() {
                        self.errs.push(
                            tok_pos(token),
                            "BAD_PROP_ORDER",
                            format!(
                                "Anchors and tags must be after the {} indicator",
                                String::from_utf16_lossy(src)
                            ),
                            false,
                        );
                    }
                    if p.found.is_some() {
                        self.errs.push(
                            tok_pos(token),
                            "UNEXPECTED_TOKEN",
                            format!(
                                "Unexpected {} in {}",
                                String::from_utf16_lossy(src),
                                flow.unwrap_or("collection")
                            ),
                            false,
                        );
                    }
                    p.found = Some(token.clone());
                    at_newline = indicator == Ty::SeqItemInd || indicator == Ty::ExplicitKeyInd;
                    has_space = false;
                }
                Ty::Comma if flow.is_some() => {
                    if p.comma.is_some() {
                        self.errs.push(
                            tok_pos(token),
                            "UNEXPECTED_TOKEN",
                            format!("Unexpected , in {}", flow.unwrap()),
                            false,
                        );
                    }
                    p.comma = Some(token.clone());
                    at_newline = false;
                    has_space = false;
                }
                t => {
                    self.errs.push(
                        tok_pos(token),
                        "UNEXPECTED_TOKEN",
                        format!("Unexpected {} token", t.name()),
                        false,
                    );
                    at_newline = false;
                    has_space = false;
                }
            }
        }
        let end = tokens.last().map_or(offset, |l| l.offset + l.source.len());
        if req_space
            && let Some(n) = next
            && n.ty != "space"
            && n.ty != "newline"
            && n.ty != "comma"
            && (n.ty != "scalar" || !n.empty_scalar)
        {
            self.errs.push(
                ErrAt::At(n.offset),
                "MISSING_CHAR",
                "Tags and anchors must be separated from the next token by white space".into(),
                false,
            );
        }
        if let Some(t) = &tab
            && ((at_newline && t.indent <= parent_indent)
                || matches!(next.map(|n| n.ty), Some("block-map" | "block-seq")))
        {
            self.errs.push(
                tok_pos(t),
                "TAB_AS_INDENT",
                "Tabs are not allowed as indentation".into(),
                false,
            );
        }
        p.comment = String::from_utf16_lossy(&comment);
        p.end = end;
        p.start = start.unwrap_or(end);
        p
    }

    fn compose_node(&mut self, ctx: &mut Ctx, token: &Token, props: &Props) -> Node {
        let at_key = ctx.at_key;
        let _ = at_key;
        let mut node: Option<Node> = None;
        match token {
            Token::FlowScalar { ty: Ty::Alias, .. } => {
                node = Some(self.compose_alias(token));
                if props.anchor.is_some() || props.tag.is_some() {
                    self.errs.push(
                        token_pos(token, self.buf),
                        "ALIAS_PROPS",
                        "An alias node must not specify any properties".into(),
                        false,
                    );
                }
            }
            Token::FlowScalar { .. } | Token::BlockScalar { .. } => {
                let mut n = self.compose_scalar(ctx, token, props.tag.as_ref());
                if let Some(a) = &props.anchor {
                    n.anchor = Some(String::from_utf16_lossy(&a.source.text(self.buf)[1..]));
                }
                node = Some(n);
            }
            Token::BlockMap { .. } | Token::BlockSeq { .. } | Token::FlowCollection { .. } => {
                let mut n = self.compose_collection(ctx, token, props);
                if let Some(a) = &props.anchor {
                    n.anchor = Some(String::from_utf16_lossy(&a.source.text(self.buf)[1..]));
                }
                node = Some(n);
            }
            other => {
                let message = match other {
                    Token::Error { message, .. } => message.clone(),
                    _ => format!("Unsupported token (type: {})", other.type_name()),
                };
                self.errs.push(
                    token_pos(other, self.buf),
                    "UNEXPECTED_TOKEN",
                    message,
                    false,
                );
            }
        }
        let mut node = match node {
            Some(n) => n,
            None => self.compose_empty_node(ctx, token.offset(), None, props),
        };
        if let Some(a) = &props.anchor
            && node.anchor.as_deref() == Some("")
        {
            self.errs.push(
                tok_pos(a),
                "BAD_ALIAS",
                "Anchor cannot be an empty string".into(),
                false,
            );
        }
        if props.space_before {
            node.space_before = true;
        }
        if !props.comment.is_empty() {
            let empty_plain = matches!(token, Token::FlowScalar { ty: Ty::Scalar, source, .. } if source.is_empty());
            if empty_plain {
                node.comment = Some(props.comment.clone());
            } else {
                node.comment_before = Some(props.comment.clone());
            }
        }
        node
    }

    fn compose_empty_node(
        &mut self,
        ctx: &mut Ctx,
        offset: usize,
        before: Option<&[SourceToken]>,
        props: &Props,
    ) -> Node {
        let off = empty_scalar_position(offset, before);
        let token = Token::FlowScalar {
            ty: Ty::Scalar,
            offset: off,
            indent: 0,
            source: Src::Buf(0, 0),
            end: None,
        };
        let mut node = self.compose_scalar(ctx, &token, props.tag.as_ref());
        if let Some(a) = &props.anchor {
            let name = String::from_utf16_lossy(&a.source.text(self.buf)[1..]);
            if name.is_empty() {
                self.errs.push(
                    tok_pos(a),
                    "BAD_ALIAS",
                    "Anchor cannot be an empty string".into(),
                    false,
                );
            }
            node.anchor = Some(name);
        }
        if props.space_before {
            node.space_before = true;
        }
        if !props.comment.is_empty() {
            node.comment = Some(props.comment.clone());
            node.range[2] = props.end;
        }
        node
    }

    fn compose_alias(&mut self, token: &Token) -> Node {
        let Token::FlowScalar {
            offset,
            source,
            end,
            ..
        } = token
        else {
            unreachable!()
        };
        let src = source.text(self.buf);
        let name = String::from_utf16_lossy(&src[1..]);
        if name.is_empty() {
            self.errs.push(
                ErrAt::At(*offset),
                "BAD_ALIAS",
                "Alias cannot be an empty string".into(),
                false,
            );
        }
        if name.ends_with(':') {
            self.errs.push(
                ErrAt::At(offset + src.len() - 1),
                "BAD_ALIAS",
                "Alias ending in : is ambiguous".into(),
                true,
            );
        }
        let value_end = offset + src.len();
        let (comment, re_off) = resolve_end(
            end.as_deref(),
            value_end,
            STRICT,
            self.buf,
            &mut |at, code, msg| self.errs.push(at, code, msg, false),
        );
        let mut n = Node::new(Kind::Alias(name), [*offset, value_end, re_off]);
        if !comment.is_empty() {
            n.comment = Some(comment);
        }
        n
    }

    /// Directives.tagName(source, onError)
    fn tag_name(&mut self, ctx: &Ctx, tag_tok: &SourceToken) -> Option<String> {
        let source = self.text(tag_tok.source);
        let pos = tok_pos(tag_tok);
        let err = |s: &mut Self, msg: String| s.errs.push(pos, "TAG_RESOLVE_FAILED", msg, false);
        if source == "!" {
            return Some("!".into());
        }
        if !source.starts_with('!') {
            err(self, format!("Not a valid tag: {source}"));
            return None;
        }
        if source[1..].starts_with('<') {
            let u: Vec<u16> = source.encode_utf16().collect();
            let verbatim = if u.len() >= 3 {
                String::from_utf16_lossy(&u[2..u.len() - 1])
            } else {
                String::new()
            };
            if verbatim == "!" || verbatim == "!!" {
                err(
                    self,
                    format!("Verbatim tags aren't resolved, so {source} is invalid."),
                );
                return None;
            }
            if !source.ends_with('>') {
                err(self, "Verbatim tags must end with a >".into());
            }
            return Some(verbatim);
        }
        let last = source.rfind('!').unwrap();
        let (handle, suffix) = (&source[..=last], &source[last + 1..]);
        if suffix.is_empty() {
            err(self, format!("The {source} tag has no suffix"));
        }
        if let Some((_, prefix)) = ctx.handles.iter().find(|(h, _)| h == handle)
            && !prefix.is_empty()
        {
            return match js::decode_uri_component(suffix) {
                Ok(s) => Some(format!("{prefix}{s}")),
                Err(e) => {
                    err(self, e);
                    None
                }
            };
        }
        if handle == "!" {
            return Some(source);
        }
        err(self, format!("Could not resolve tag: {source}"));
        None
    }

    fn compose_scalar(
        &mut self,
        ctx: &mut Ctx,
        token: &Token,
        tag_tok: Option<&SourceToken>,
    ) -> Node {
        let buf = self.buf;
        let res = {
            let errs = &mut self.errs;
            let mut on =
                |at: ErrAt, code: &'static str, msg: String| errs.push(at, code, msg, false);
            match token {
                Token::BlockScalar { .. } => {
                    resolve_block_scalar(ctx.at_root, token, STRICT, buf, &mut on)
                }
                _ => resolve_flow_scalar(token, STRICT, buf, &mut on),
            }
        };
        let value = String::from_utf16_lossy(&res.value);
        let tag_name = tag_tok.and_then(|t| self.tag_name(ctx, t));
        let err_pos = tag_tok
            .map(tok_pos)
            .unwrap_or_else(|| token_pos(token, buf));
        let tag: ScalarTag = if let Some(tn) = &tag_name {
            self.find_scalar_tag_by_name(ctx, &value, tn, tag_tok.unwrap())
        } else if matches!(token, Token::FlowScalar { ty: Ty::Scalar, .. }) {
            ctx.tags
                .iter()
                .find_map(|t| match t.tag {
                    Tag::Scalar(s)
                        if (t.default == TDef::Yes || (ctx.at_key && t.default == TDef::Key))
                            && t.has_test
                            && s.test(&value) =>
                    {
                        Some(s)
                    }
                    _ => None,
                })
                .unwrap_or(ScalarTag::Str)
        } else {
            ScalarTag::Str
        };
        let (sval, mfd) = match tag.resolve(&value) {
            Ok(v) => v,
            Err(msg) => {
                self.errs.push(err_pos, "TAG_RESOLVE_FAILED", msg, false);
                (SVal::Str(value.clone()), None)
            }
        };
        let mut n = Node::new(
            Kind::Scalar(Scalar {
                value: sval,
                ty: res.ty,
                source: value,
                format: tag.format(),
                min_fraction_digits: mfd,
            }),
            res.range,
        );
        if let Some(tn) = tag_name {
            n.tag = Some(tn);
        }
        if !res.comment.is_empty() {
            n.comment = Some(res.comment);
        }
        n
    }

    fn find_scalar_tag_by_name(
        &mut self,
        ctx: &mut Ctx,
        value: &str,
        tag_name: &str,
        tag_tok: &SourceToken,
    ) -> ScalarTag {
        if tag_name == "!" {
            return ScalarTag::Str;
        }
        let mut with_test = Vec::new();
        for t in &ctx.tags {
            if let Tag::Scalar(s) = t.tag
                && s.name() == tag_name
            {
                if t.default == TDef::Yes && t.has_test || (t.default == TDef::Key && t.has_test) {
                    with_test.push(s);
                } else {
                    return s;
                }
            }
        }
        for s in with_test {
            if s.test(value) {
                return s;
            }
        }
        if let Some(Tag::Scalar(s)) = tags::known_tag(ctx.schema, tag_name) {
            ctx.tags.push(TagEntry {
                tag: Tag::Scalar(s),
                default: TDef::No,
                has_test: false,
            });
            return s;
        }
        self.errs.push(
            tok_pos(tag_tok),
            "TAG_RESOLVE_FAILED",
            format!("Unresolved tag: {tag_name}"),
            tag_name != "tag:yaml.org,2002:str",
        );
        ScalarTag::Str
    }

    fn compose_collection(&mut self, ctx: &mut Ctx, token: &Token, props: &Props) -> Node {
        let tag_tok = props.tag.as_ref();
        let tag_name = tag_tok.and_then(|t| self.tag_name(ctx, t));
        if let Token::BlockSeq { .. } = token {
            let last_prop = match (&props.anchor, tag_tok) {
                (Some(a), Some(t)) => Some(if a.offset > t.offset { a } else { t }),
                (Some(a), None) => Some(a),
                (None, t) => t,
            };
            if let Some(lp) = last_prop
                && props
                    .newline_after_prop
                    .as_ref()
                    .is_none_or(|nl| nl.offset < lp.offset)
            {
                self.errs.push(
                    tok_pos(lp),
                    "MISSING_CHAR",
                    "Missing newline after block sequence props".into(),
                    false,
                );
            }
        }
        let exp_map = match token {
            Token::BlockMap { .. } => true,
            Token::BlockSeq { .. } => false,
            Token::FlowCollection { start, .. } => start.source.text(self.buf) == [0x7B],
            _ => unreachable!(),
        };
        let map_tag = CollTag::Map.name();
        let seq_tag = CollTag::Seq.name();
        if tag_tok.is_none()
            || tag_name.is_none()
            || tag_name.as_deref() == Some("!")
            || (tag_name.as_deref() == Some(map_tag.as_str()) && exp_map)
            || (tag_name.as_deref() == Some(seq_tag.as_str()) && !exp_map)
        {
            return self.resolve_collection(ctx, token, tag_name.as_deref(), None);
        }
        let tn = tag_name.unwrap();
        let mut found = ctx.tags.iter().find_map(|t| match t.tag {
            Tag::Coll(c) if c.name() == tn && c.is_map() == exp_map => Some(c),
            _ => None,
        });
        if found.is_none() {
            match tags::known_tag(ctx.schema, &tn) {
                Some(Tag::Coll(c)) if c.is_map() == exp_map => {
                    ctx.tags.push(TagEntry {
                        tag: Tag::Coll(c),
                        default: TDef::No,
                        has_test: false,
                    });
                    found = Some(c);
                }
                kt => {
                    let exp = if exp_map { "map" } else { "seq" };
                    match kt {
                        Some(k) => {
                            let expects = match k {
                                Tag::Coll(c) => {
                                    if c.is_map() {
                                        "map"
                                    } else {
                                        "seq"
                                    }
                                }
                                Tag::Scalar(_) => "scalar",
                            };
                            self.errs.push(
                                tok_pos(tag_tok.unwrap()),
                                "BAD_COLLECTION_TYPE",
                                format!(
                                    "{} used for {exp} collection, but expects {expects}",
                                    k.name()
                                ),
                                true,
                            );
                        }
                        None => self.errs.push(
                            tok_pos(tag_tok.unwrap()),
                            "TAG_RESOLVE_FAILED",
                            format!("Unresolved tag: {tn}"),
                            true,
                        ),
                    }
                    return self.resolve_collection(ctx, token, Some(&tn), None);
                }
            }
        }
        let c = found.unwrap();
        let coll = self.resolve_collection(ctx, token, Some(&tn), Some(c));
        let range = coll.range;
        let pos = tok_pos(tag_tok.unwrap());
        let mut node = self.resolve_coll_tag(c, coll, pos);
        node.range = range;
        node.tag = Some(tn);
        node
    }

    /// The collection tags' resolve(): map/seq checks, !!set, !!omap and !!pairs.
    fn resolve_coll_tag(&mut self, c: CollTag, mut coll: Node, pos: ErrAt) -> Node {
        let err = |s: &mut Self, m: String| s.errs.push(pos, "TAG_RESOLVE_FAILED", m, false);
        match c {
            CollTag::Map => {
                if !coll.is_map() {
                    err(self, "Expected a mapping for this tag".into());
                }
                coll
            }
            CollTag::Seq => {
                if !coll.is_seq() {
                    err(self, "Expected a sequence for this tag".into());
                }
                coll
            }
            CollTag::Set => {
                if let Kind::Map { items, class, .. } = &mut coll.kind {
                    if items.iter().all(pair_value_null_like) {
                        *class = MapClass::Set;
                    } else {
                        err(self, "Set items must all have null values".into());
                    }
                } else {
                    err(self, "Expected a mapping for this tag".into());
                }
                coll
            }
            CollTag::Pairs | CollTag::OMap => {
                let Kind::Seq { items, class, .. } = &mut coll.kind else {
                    err(self, "Expected a sequence for this tag".into());
                    return coll;
                };
                let mut msgs = Vec::new();
                for it in items.iter_mut() {
                    let Item::Node(n) = it else { continue };
                    let pair = match &mut n.kind {
                        Kind::Map { items: mi, .. } => {
                            if mi.len() > 1 {
                                msgs.push(
                                    "Each pair must have its own sequence indicator".to_string(),
                                );
                            }
                            let mut pair = if mi.is_empty() {
                                Pair {
                                    key: Some(Node::new(Kind::Scalar(null_scalar()), [0, 0, 0])),
                                    value: None,
                                }
                            } else {
                                mi.remove(0)
                            };
                            if let Some(cb) = n.comment_before.take()
                                && let Some(k) = pair.key.as_mut()
                            {
                                k.comment_before = Some(match k.comment_before.take() {
                                    Some(kcb) if !kcb.is_empty() => format!("{cb}\n{kcb}"),
                                    _ => cb,
                                });
                            }
                            if let Some(c) = n.comment.take() {
                                let cn = if pair.value.is_some() {
                                    pair.value.as_mut()
                                } else {
                                    pair.key.as_mut()
                                };
                                if let Some(cn) = cn {
                                    cn.comment = Some(match cn.comment.take() {
                                        Some(cc) if !cc.is_empty() => format!("{c}\n{cc}"),
                                        _ => c,
                                    });
                                }
                            }
                            pair
                        }
                        _ => Pair {
                            key: Some(n.clone()),
                            value: None,
                        },
                    };
                    *it = Item::Pair(pair);
                }
                for m in msgs {
                    err(self, m);
                }
                if c == CollTag::OMap {
                    let mut seen: Vec<SVal> = Vec::new();
                    let mut dups = Vec::new();
                    for it in items.iter() {
                        if let Item::Pair(Pair { key: Some(k), .. }) = it
                            && let Kind::Scalar(s) = &k.kind
                        {
                            if seen.iter().any(|v| sval_strict_eq(v, &s.value)) {
                                dups.push(format!(
                                    "Ordered maps must not include duplicate keys: {}",
                                    sval_display(&s.value)
                                ));
                            } else {
                                seen.push(s.value.clone());
                            }
                        }
                    }
                    *class = SeqClass::OMap;
                    for d in dups {
                        err(self, d);
                    }
                }
                coll
            }
        }
    }

    fn resolve_collection(
        &mut self,
        ctx: &mut Ctx,
        token: &Token,
        tag_name: Option<&str>,
        tag: Option<CollTag>,
    ) -> Node {
        let mut coll = match token {
            Token::BlockMap { .. } => self.resolve_block_map(ctx, token, tag),
            Token::BlockSeq { .. } => self.resolve_block_seq(ctx, token, tag),
            _ => self.resolve_flow_collection(ctx, token, tag),
        };
        let own = if coll.is_map() {
            CollTag::Map.name()
        } else {
            CollTag::Seq.name()
        };
        match tag_name {
            Some(t) if t == "!" || t == own => coll.tag = Some(own),
            Some(t) => coll.tag = Some(t.to_string()),
            None => {}
        }
        coll
    }

    fn resolve_block_map(&mut self, ctx: &mut Ctx, token: &Token, _tag: Option<CollTag>) -> Node {
        let Token::BlockMap {
            offset: bm_offset,
            indent: bm_indent,
            items,
        } = token
        else {
            unreachable!()
        };
        let mut pairs: Vec<Pair> = Vec::new();
        let mut map_comment: Option<String> = None;
        if ctx.at_root {
            ctx.at_root = false;
        }
        let mut offset = *bm_offset;
        let mut comment_end: Option<usize> = None;
        for item in items {
            let CItem {
                start,
                key,
                sep,
                value,
                ..
            } = item;
            let key_tok = item.key_token();
            let next = next_of_token(key_tok, self.buf)
                .or_else(|| next_of_source(sep.as_ref().and_then(|s| s.first())));
            let key_props = self.resolve_props(
                start,
                None,
                Ty::ExplicitKeyInd,
                next,
                offset,
                *bm_indent,
                true,
            );
            let implicit_key = key_props.found.is_none();
            if implicit_key {
                if let Some(k) = key_tok {
                    if matches!(k, Token::BlockSeq { .. }) {
                        self.errs.push(
                            ErrAt::At(offset),
                            "BLOCK_AS_IMPLICIT_KEY",
                            "A block sequence may not be used as an implicit map key".into(),
                            false,
                        );
                    } else if token_indent(k).is_some_and(|i| i != *bm_indent) {
                        self.errs.push(
                            ErrAt::At(offset),
                            "BAD_INDENT",
                            "All mapping items must start at the same column".into(),
                            false,
                        );
                    }
                }
                if key_props.anchor.is_none() && key_props.tag.is_none() && sep.is_none() {
                    comment_end = Some(key_props.end);
                    if !key_props.comment.is_empty() {
                        map_comment = Some(match map_comment.take() {
                            Some(c) => format!("{c}\n{}", key_props.comment),
                            None => key_props.comment.clone(),
                        });
                    }
                    continue;
                }
                if key_props.newline_after_prop.is_some() || contains_newline(key_tok, self.buf) {
                    let at = match key_tok {
                        Some(k) => token_pos(k, self.buf),
                        None => start.last().map(tok_pos).unwrap_or(ErrAt::At(offset)),
                    };
                    self.errs.push(
                        at,
                        "MULTILINE_IMPLICIT_KEY",
                        "Implicit keys need to be on a single line".into(),
                        false,
                    );
                }
            } else if key_props.found.as_ref().map(|f| f.indent) != Some(*bm_indent) {
                self.errs.push(
                    ErrAt::At(offset),
                    "BAD_INDENT",
                    "All mapping items must start at the same column".into(),
                    false,
                );
            }
            ctx.at_key = true;
            let key_start = key_props.end;
            let key_node = match key_tok {
                Some(k) => self.compose_node(ctx, k, &key_props),
                None => self.compose_empty_node(ctx, key_start, Some(start), &key_props),
            };
            ctx.at_key = false;
            if self.map_includes(&pairs, &key_node) {
                self.errs.push(
                    ErrAt::At(key_start),
                    "DUPLICATE_KEY",
                    "Map keys must be unique".into(),
                    false,
                );
            }
            let start_on_newline =
                key_tok.is_none() || matches!(key_tok, Some(Token::BlockScalar { .. }));
            let _ = key;
            let value_props = self.resolve_props(
                sep.as_deref().unwrap_or(&[]),
                None,
                Ty::MapValueInd,
                next_of_token(value.as_deref(), self.buf),
                key_node.range[2],
                *bm_indent,
                start_on_newline,
            );
            offset = value_props.end;
            if let Some(found) = &value_props.found {
                if implicit_key {
                    if matches!(value.as_deref(), Some(Token::BlockMap { .. }))
                        && !value_props.has_newline
                    {
                        self.errs.push(
                            ErrAt::At(offset),
                            "BLOCK_AS_IMPLICIT_KEY",
                            "Nested mappings are not allowed in compact mappings".into(),
                            false,
                        );
                    }
                    if key_props.start + 1024 < found.offset {
                        self.errs.push(range_at(key_node.range), "KEY_OVER_1024_CHARS", "The : indicator must be at most 1024 chars after the start of an implicit block mapping key".into(), false);
                    }
                }
                let value_node = match value.as_deref() {
                    Some(v) => self.compose_node(ctx, v, &value_props),
                    None => self.compose_empty_node(ctx, offset, sep.as_deref(), &value_props),
                };
                offset = value_node.range[2];
                pairs.push(Pair {
                    key: Some(key_node),
                    value: Some(value_node),
                });
            } else {
                if implicit_key {
                    self.errs.push(
                        range_at(key_node.range),
                        "MISSING_CHAR",
                        "Implicit map keys need to be followed by map values".into(),
                        false,
                    );
                }
                let mut key_node = key_node;
                if !value_props.comment.is_empty() {
                    key_node.comment = Some(match key_node.comment.take() {
                        Some(c) => format!("{c}\n{}", value_props.comment),
                        None => value_props.comment.clone(),
                    });
                }
                pairs.push(Pair {
                    key: Some(key_node),
                    value: None,
                });
            }
        }
        if let Some(ce) = comment_end
            && ce < offset
        {
            self.errs.push(
                ErrAt::At(ce),
                "IMPOSSIBLE",
                "Map comment with trailing content".into(),
                false,
            );
        }
        let mut n = Node::new(
            Kind::Map {
                items: pairs,
                flow: false,
                class: MapClass::Map,
            },
            [*bm_offset, offset, comment_end.unwrap_or(offset)],
        );
        n.comment = map_comment;
        n
    }

    fn resolve_block_seq(&mut self, ctx: &mut Ctx, token: &Token, _tag: Option<CollTag>) -> Node {
        let Token::BlockSeq {
            offset: bs_offset,
            indent,
            items,
        } = token
        else {
            unreachable!()
        };
        if ctx.at_root {
            ctx.at_root = false;
        }
        if ctx.at_key {
            ctx.at_key = false;
        }
        let mut out: Vec<Item> = Vec::new();
        let mut seq_comment: Option<String> = None;
        let mut offset = *bs_offset;
        let mut comment_end: Option<usize> = None;
        for it in items {
            let value = it.value.as_deref();
            let props = self.resolve_props(
                &it.start,
                None,
                Ty::SeqItemInd,
                next_of_token(value, self.buf),
                offset,
                *indent,
                true,
            );
            if props.found.is_none() {
                if props.anchor.is_some() || props.tag.is_some() || value.is_some() {
                    if matches!(value, Some(Token::BlockSeq { .. })) {
                        self.errs.push(
                            ErrAt::At(props.end),
                            "BAD_INDENT",
                            "All sequence items must start at the same column".into(),
                            false,
                        );
                    } else {
                        self.errs.push(
                            ErrAt::At(offset),
                            "MISSING_CHAR",
                            "Sequence item without - indicator".into(),
                            false,
                        );
                    }
                } else {
                    comment_end = Some(props.end);
                    if !props.comment.is_empty() {
                        seq_comment = Some(props.comment.clone());
                    }
                    continue;
                }
            }
            let node = match value {
                Some(v) => self.compose_node(ctx, v, &props),
                None => self.compose_empty_node(ctx, props.end, Some(&it.start), &props),
            };
            offset = node.range[2];
            out.push(Item::Node(node));
        }
        let mut n = Node::new(
            Kind::Seq {
                items: out,
                flow: false,
                class: SeqClass::Seq,
            },
            [*bs_offset, offset, comment_end.unwrap_or(offset)],
        );
        n.comment = seq_comment;
        n
    }

    fn resolve_flow_collection(
        &mut self,
        ctx: &mut Ctx,
        token: &Token,
        _tag: Option<CollTag>,
    ) -> Node {
        let Token::FlowCollection {
            offset: fc_offset,
            indent: fc_indent,
            start: fc_start,
            items,
            end: fc_end,
        } = token
        else {
            unreachable!()
        };
        let is_map = fc_start.source.text(self.buf) == [0x7B];
        let fc_name = if is_map { "flow map" } else { "flow sequence" };
        let at_root = ctx.at_root;
        if at_root {
            ctx.at_root = false;
        }
        if ctx.at_key {
            ctx.at_key = false;
        }
        let mut map_items: Vec<Pair> = Vec::new();
        let mut seq_items: Vec<Item> = Vec::new();
        let mut coll_comment: Option<String> = None;
        let mut offset = fc_offset + fc_start.source.len();
        let n_items = items.len();
        for (i, item) in items.iter().enumerate() {
            let CItem {
                start, sep, value, ..
            } = item;
            let key_tok = item.key_token();
            let next = next_of_token(key_tok, self.buf)
                .or_else(|| next_of_source(sep.as_ref().and_then(|s| s.first())));
            let mut props = self.resolve_props(
                start,
                Some(fc_name),
                Ty::ExplicitKeyInd,
                next,
                offset,
                *fc_indent,
                false,
            );
            if props.found.is_none() {
                if props.anchor.is_none() && props.tag.is_none() && sep.is_none() && value.is_none()
                {
                    if let (0, Some(comma)) = (i, props.comma.as_ref()) {
                        self.errs.push(
                            tok_pos(comma),
                            "UNEXPECTED_TOKEN",
                            format!("Unexpected , in {fc_name}"),
                            false,
                        );
                    } else if i + 1 < n_items {
                        self.errs.push(
                            ErrAt::At(props.start),
                            "UNEXPECTED_TOKEN",
                            format!("Unexpected empty item in {fc_name}"),
                            false,
                        );
                    }
                    if !props.comment.is_empty() {
                        coll_comment = Some(match coll_comment.take() {
                            Some(c) => format!("{c}\n{}", props.comment),
                            None => props.comment.clone(),
                        });
                    }
                    offset = props.end;
                    continue;
                }
                if !is_map && STRICT && contains_newline(key_tok, self.buf) {
                    self.errs.push(
                        token_pos(key_tok.unwrap(), self.buf),
                        "MULTILINE_IMPLICIT_KEY",
                        "Implicit keys of flow sequence pairs need to be on a single line".into(),
                        false,
                    );
                }
            }
            if i == 0 {
                if let Some(c) = &props.comma {
                    self.errs.push(
                        tok_pos(c),
                        "UNEXPECTED_TOKEN",
                        format!("Unexpected , in {fc_name}"),
                        false,
                    );
                }
            } else {
                if props.comma.is_none() {
                    self.errs.push(
                        ErrAt::At(props.start),
                        "MISSING_CHAR",
                        format!("Missing , between {fc_name} items"),
                        false,
                    );
                }
                if !props.comment.is_empty() {
                    let mut prev_item_comment: Option<String> = None;
                    for st in start {
                        match st.ty {
                            Ty::Comma | Ty::Space => {}
                            Ty::Comment => {
                                prev_item_comment =
                                    Some(String::from_utf16_lossy(&st.source.text(self.buf)[1..]));
                                break;
                            }
                            _ => break,
                        }
                    }
                    if let Some(pic) = prev_item_comment.filter(|p| !p.is_empty()) {
                        let prev: Option<&mut Node> = if is_map {
                            map_items.last_mut().map(|p| match p.value.as_mut() {
                                Some(v) => v,
                                None => p.key.as_mut().unwrap(),
                            })
                        } else {
                            seq_items.last_mut().map(|it| match it {
                                Item::Node(n) => n,
                                Item::Pair(p) => match p.value.as_mut() {
                                    Some(v) => v,
                                    None => p.key.as_mut().unwrap(),
                                },
                            })
                        };
                        if let Some(prev) = prev {
                            prev.comment = Some(match prev.comment.take() {
                                Some(c) => format!("{c}\n{pic}"),
                                None => pic.clone(),
                            });
                        }
                        let cu: Vec<u16> = props.comment.encode_utf16().collect();
                        let skip = js::utf16_len(&pic) + 1;
                        props.comment = if skip >= cu.len() {
                            String::new()
                        } else {
                            String::from_utf16_lossy(&cu[skip..])
                        };
                    }
                }
            }
            if !is_map && sep.is_none() && props.found.is_none() {
                let value_node = match value.as_deref() {
                    Some(v) => self.compose_node(ctx, v, &props),
                    None => self.compose_empty_node(ctx, props.end, None, &props),
                };
                offset = value_node.range[2];
                if is_block(value.as_deref()) {
                    self.errs.push(
                        range_at(value_node.range),
                        "BLOCK_IN_FLOW",
                        "Block collections are not allowed within flow collections".into(),
                        false,
                    );
                }
                seq_items.push(Item::Node(value_node));
            } else {
                ctx.at_key = true;
                let key_start = props.end;
                let key_node = match key_tok {
                    Some(k) => self.compose_node(ctx, k, &props),
                    None => self.compose_empty_node(ctx, key_start, Some(start), &props),
                };
                if is_block(key_tok) {
                    self.errs.push(
                        range_at(key_node.range),
                        "BLOCK_IN_FLOW",
                        "Block collections are not allowed within flow collections".into(),
                        false,
                    );
                }
                ctx.at_key = false;
                let value_props = self.resolve_props(
                    sep.as_deref().unwrap_or(&[]),
                    Some(fc_name),
                    Ty::MapValueInd,
                    next_of_token(value.as_deref(), self.buf),
                    key_node.range[2],
                    *fc_indent,
                    false,
                );
                if let Some(found) = &value_props.found {
                    if !is_map && props.found.is_none() && STRICT {
                        if let Some(sep) = sep {
                            for st in sep {
                                if st.offset == found.offset && st.ty == found.ty {
                                    break;
                                }
                                if st.ty == Ty::Newline {
                                    self.errs.push(tok_pos(st), "MULTILINE_IMPLICIT_KEY", "Implicit keys of flow sequence pairs need to be on a single line".into(), false);
                                    break;
                                }
                            }
                        }
                        if props.start + 1024 < found.offset {
                            self.errs.push(tok_pos(found), "KEY_OVER_1024_CHARS", "The : indicator must be at most 1024 chars after the start of an implicit flow sequence key".into(), false);
                        }
                    }
                } else if let Some(v) = value.as_deref() {
                    let starts_colon = match v {
                        Token::FlowScalar { source, .. } | Token::BlockScalar { source, .. } => {
                            source.text(self.buf).first() == Some(&0x3A)
                        }
                        Token::Source(s) => s.source.text(self.buf).first() == Some(&0x3A),
                        _ => false,
                    };
                    if starts_colon {
                        self.errs.push(
                            token_pos(v, self.buf),
                            "MISSING_CHAR",
                            format!("Missing space after : in {fc_name}"),
                            false,
                        );
                    } else {
                        self.errs.push(
                            ErrAt::At(value_props.start),
                            "MISSING_CHAR",
                            format!("Missing , or : between {fc_name} items"),
                            false,
                        );
                    }
                }
                let value_node = match value.as_deref() {
                    Some(v) => Some(self.compose_node(ctx, v, &value_props)),
                    None if value_props.found.is_some() => Some(self.compose_empty_node(
                        ctx,
                        value_props.end,
                        sep.as_deref(),
                        &value_props,
                    )),
                    None => None,
                };
                let mut key_node = key_node;
                if let Some(vn) = &value_node {
                    if is_block(value.as_deref()) {
                        self.errs.push(
                            range_at(vn.range),
                            "BLOCK_IN_FLOW",
                            "Block collections are not allowed within flow collections".into(),
                            false,
                        );
                    }
                } else if !value_props.comment.is_empty() {
                    key_node.comment = Some(match key_node.comment.take() {
                        Some(c) => format!("{c}\n{}", value_props.comment),
                        None => value_props.comment.clone(),
                    });
                }
                let new_offset = value_node.as_ref().map_or(value_props.end, |v| v.range[2]);
                if is_map {
                    let pair = Pair {
                        key: Some(key_node),
                        value: value_node,
                    };
                    if self.map_includes(&map_items, pair.key.as_ref().unwrap()) {
                        self.errs.push(
                            ErrAt::At(key_start),
                            "DUPLICATE_KEY",
                            "Map keys must be unique".into(),
                            false,
                        );
                    }
                    map_items.push(pair);
                } else {
                    let end_range = value_node.as_ref().map_or(key_node.range, |v| v.range);
                    let r = [key_node.range[0], end_range[1], end_range[2]];
                    let m = Node::new(
                        Kind::Map {
                            items: vec![Pair {
                                key: Some(key_node),
                                value: value_node,
                            }],
                            flow: true,
                            class: MapClass::Map,
                        },
                        r,
                    );
                    seq_items.push(Item::Node(m));
                }
                offset = new_offset;
            }
        }
        let expected_end: u16 = if is_map { 0x7D } else { 0x5D };
        let mut ee: Vec<SourceToken> = fc_end.iter().skip(1).cloned().collect();
        let ce = fc_end.first();
        let mut ce_pos = offset;
        if ce.is_some_and(|c| c.source.text(self.buf) == [expected_end]) {
            let c = ce.unwrap();
            ce_pos = c.offset + c.source.len();
        } else {
            let name = if is_map { "Flow map" } else { "Flow sequence" };
            let ec = expected_end as u8 as char;
            let msg = if at_root {
                format!("{name} must end with a {ec}")
            } else {
                format!(
                    "{name} in block collection must be sufficiently indented and end with a {ec}"
                )
            };
            self.errs.push(
                ErrAt::At(offset),
                if at_root {
                    "MISSING_CHAR"
                } else {
                    "BAD_INDENT"
                },
                msg,
                false,
            );
            if let Some(c) = ce
                && c.source.len() != 1
            {
                ee.insert(0, c.clone());
            }
        }
        let range = if !ee.is_empty() {
            let (comment, eoff) =
                resolve_end(Some(&ee), ce_pos, STRICT, self.buf, &mut |at, code, msg| {
                    self.errs.push(at, code, msg, false)
                });
            if !comment.is_empty() {
                coll_comment = Some(match coll_comment.take() {
                    Some(c) => format!("{c}\n{comment}"),
                    None => comment,
                });
            }
            [*fc_offset, ce_pos, eoff]
        } else {
            [*fc_offset, ce_pos, ce_pos]
        };
        let kind = if is_map {
            Kind::Map {
                items: map_items,
                flow: true,
                class: MapClass::Map,
            }
        } else {
            Kind::Seq {
                items: seq_items,
                flow: true,
                class: SeqClass::Seq,
            }
        };
        let mut n = Node::new(kind, range);
        n.comment = coll_comment;
        n
    }

    fn map_includes(&self, pairs: &[Pair], search: &Node) -> bool {
        if !self.opts.unique_keys {
            return false;
        }
        let Kind::Scalar(b) = &search.kind else {
            return false;
        };
        pairs.iter().any(|p| matches!(p.key.as_ref().map(|k| &k.kind), Some(Kind::Scalar(a)) if sval_strict_eq(&a.value, &b.value)))
    }
}

fn null_scalar() -> Scalar {
    Scalar {
        value: SVal::Null,
        ty: None,
        source: String::new(),
        format: None,
        min_fraction_digits: None,
    }
}

/// Collection.hasAllNullValues(true) for one pair.
fn pair_value_null_like(p: &Pair) -> bool {
    match &p.value {
        None => true,
        Some(n) => {
            matches!(&n.kind, Kind::Scalar(s) if s.value == SVal::Null)
                && n.comment_before.as_deref().is_none_or(str::is_empty)
                && n.comment.as_deref().is_none_or(str::is_empty)
                && n.tag.as_deref().is_none_or(str::is_empty)
        }
    }
}

/// JS `===` on scalar values: objects (Buffer, Date) and symbols are never equal to another value.
pub fn sval_strict_eq(a: &SVal, b: &SVal) -> bool {
    match (a, b) {
        (SVal::Null, SVal::Null) => true,
        (SVal::Bool(x), SVal::Bool(y)) => x == y,
        (SVal::Num(x), SVal::Num(y)) => x == y,
        (SVal::Str(x), SVal::Str(y)) => x == y,
        _ => false,
    }
}

/// `${value}` of a scalar value.
pub fn sval_display(v: &SVal) -> String {
    match v {
        SVal::Null => "null".into(),
        SVal::Bool(b) => b.to_string(),
        SVal::Num(n) => js::number_to_string(*n),
        SVal::Str(s) => s.clone(),
        SVal::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        SVal::Date(t) => js::date_to_string(*t),
        SVal::Merge => "Symbol(<<)".into(),
    }
}

fn is_block(t: Option<&Token>) -> bool {
    matches!(t, Some(Token::BlockMap { .. } | Token::BlockSeq { .. }))
}

/// `'indent' in key` for CST tokens that carry one.
fn token_indent(t: &Token) -> Option<usize> {
    match t {
        Token::FlowScalar { indent, .. }
        | Token::BlockScalar { indent, .. }
        | Token::BlockMap { indent, .. }
        | Token::BlockSeq { indent, .. }
        | Token::FlowCollection { indent, .. } => Some(*indent),
        Token::Source(s) => Some(s.indent),
        _ => None,
    }
}

fn token_len(_t: &Token) -> usize {
    1
}

fn contains_newline(key: Option<&Token>, buf: &[u16]) -> bool {
    let Some(key) = key else { return false };
    match key {
        Token::FlowScalar { source, end, .. } => {
            source.text(buf).contains(&0x0A)
                || end
                    .as_ref()
                    .is_some_and(|e| e.iter().any(|st| st.ty == Ty::Newline))
        }
        Token::FlowCollection { items, .. } => items.iter().any(|it| {
            it.start.iter().any(|st| st.ty == Ty::Newline)
                || it
                    .sep
                    .as_ref()
                    .is_some_and(|s| s.iter().any(|st| st.ty == Ty::Newline))
                || contains_newline(it.key_token(), buf)
                || contains_newline(it.value.as_deref(), buf)
        }),
        _ => true,
    }
}

fn empty_scalar_position(mut offset: usize, before: Option<&[SourceToken]>) -> usize {
    let Some(before) = before else { return offset };
    let mut i = before.len();
    while i > 0 {
        let st = &before[i - 1];
        match st.ty {
            Ty::Space | Ty::Comment | Ty::Newline => {
                offset -= st.source.len();
                i -= 1;
                continue;
            }
            _ => {}
        }
        let mut j = i;
        while j < before.len() && before[j].ty == Ty::Space {
            offset += before[j].source.len();
            j += 1;
        }
        break;
    }
    offset
}

/// String.prototype.trim (JS whitespace).
fn js_trim(s: &str) -> &str {
    s.trim_matches(js::is_js_whitespace)
}

/// split(/[ \t]+/)
fn split_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut cur = 0;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b' ' || b[i] == b'\t' {
            out.push(&s[cur..i]);
            while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
                i += 1;
            }
            cur = i;
        } else {
            i += 1;
        }
    }
    out.push(&s[cur..]);
    out
}
