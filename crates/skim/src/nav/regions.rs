//! Comment and string spans of a source file (src/nav/regions.ts).

use tsrs_ast::Kind;
use tsrs_core::{LanguageVariant, ScriptTarget};
use tsrs_scanner::Scanner;

use crate::lang::{is_syntax_language, is_typescript_family, language_of, tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    Code,
    Comment,
    String,
    /// Files without a known source language: no comment/string classification.
    Text,
}

impl RegionKind {
    pub fn name(self) -> &'static str {
        match self {
            RegionKind::Code => "code",
            RegionKind::Comment => "comment",
            RegionKind::String => "string",
            RegionKind::Text => "text",
        }
    }
}

/// Comment and string spans as [start, end) UTF-16 offsets; everything else is code.
pub struct Regions {
    text_only: bool,
    spans: Vec<(usize, usize, RegionKind)>,
}

impl Regions {
    fn from_spans(mut spans: Vec<(usize, usize, RegionKind)>) -> Regions {
        spans.sort_by_key(|s| s.0);
        Regions {
            text_only: false,
            spans,
        }
    }

    pub fn kind_at(&self, offset: usize) -> RegionKind {
        if self.text_only {
            return RegionKind::Text;
        }
        let (mut lo, mut hi) = (0i64, self.spans.len() as i64 - 1);
        while lo <= hi {
            let mid = (lo + hi) >> 1;
            let s = self.spans[mid as usize];
            if offset < s.0 {
                hi = mid - 1;
            } else if offset >= s.1 {
                lo = mid + 1;
            } else {
                return s.2;
            }
        }
        RegionKind::Code
    }
}

fn expression_end(k: Kind) -> bool {
    matches!(
        k,
        Kind::Identifier
            | Kind::CloseParenToken
            | Kind::CloseBracketToken
            | Kind::CloseBraceToken
            | Kind::NumericLiteral
            | Kind::BigIntLiteral
            | Kind::StringLiteral
            | Kind::NoSubstitutionTemplateLiteral
            | Kind::TemplateTail
            | Kind::RegularExpressionLiteral
            | Kind::ThisKeyword
            | Kind::SuperKeyword
            | Kind::TrueKeyword
            | Kind::FalseKeyword
            | Kind::NullKeyword
            | Kind::PlusPlusToken
            | Kind::MinusMinusToken
    )
}

/// A value lent out as 'static to an API that asks for it, and freed when this is dropped, also by a panic. A raw
/// pointer owns it: a Box must not be moved or freed while references derived from it are live or were shared.
struct Lent<T: ?Sized>(*mut T);

impl<T: ?Sized + 'static> Lent<T> {
    fn new(value: Box<T>) -> Lent<T> {
        Lent(Box::into_raw(value))
    }

    /// # Safety
    /// The reference and everything derived from it must be gone before this is dropped.
    unsafe fn get(&self) -> &'static T {
        // SAFETY: the pointer comes from Box::into_raw and is freed only by drop
        unsafe { &*self.0 }
    }
}

impl<T: ?Sized> Drop for Lent<T> {
    fn drop(&mut self) {
        // SAFETY: the pointer comes from Box::into_raw, and get's callers have dropped their references
        drop(unsafe { Box::from_raw(self.0) });
    }
}

/// TS/JS: the compiler's scanner, rescanning template continuations and regular expressions by context.
fn script_regions(file: &str, text: &str) -> Regions {
    let variant = if skim_core::re!(r"\.(tsx|jsx)$").test(file) {
        LanguageVariant::JSX
    } else {
        LanguageVariant::Standard
    };
    let lent = Lent::new(Box::<str>::from(text));
    // UTF-16 offset of each byte offset, only needed for non-ASCII text
    let utf16: Option<Vec<usize>> = if text.is_ascii() {
        None
    } else {
        let mut map = vec![0usize; text.len() + 1];
        let mut u = 0;
        for (i, c) in text.char_indices() {
            for b in 0..c.len_utf8() {
                map[i + b] = u;
            }
            u += c.len_utf16();
        }
        map[text.len()] = u;
        Some(map)
    };
    let at = |b: u32| utf16.as_ref().map_or(b as usize, |m| m[b as usize]);
    let mut spans: Vec<(usize, usize, RegionKind)> = Vec::new();
    {
        let mut scanner = Scanner::new();
        scanner.set_script_target(ScriptTarget::LATEST);
        scanner.set_language_variant(variant);
        scanner.set_skip_trivia(false);
        // SAFETY: the scanner alone keeps the text, and is dropped before lent, declared above, on every path
        scanner.set_text(unsafe { lent.get() });
        // brace depth at each open template substitution
        let mut templates: Vec<i64> = Vec::new();
        let mut depth: i64 = 0;
        let mut prev = Kind::Unknown;
        let shebang_end = if text.starts_with("#!") {
            text.find('\n').unwrap_or(text.len()) as u32
        } else {
            0
        };
        loop {
            let mut kind = scanner.scan();
            if kind == Kind::EndOfFile {
                break;
            }
            if scanner.token_end() <= shebang_end {
                continue;
            }
            if kind == Kind::CloseBraceToken && templates.last() == Some(&depth) {
                kind = scanner.re_scan_template_token(false);
                if kind == Kind::TemplateTail {
                    templates.pop();
                }
            } else if (kind == Kind::SlashToken || kind == Kind::SlashEqualsToken)
                && !expression_end(prev)
            {
                kind = scanner.re_scan_slash_token(false);
            }
            let (start, end) = (at(scanner.token_start()), at(scanner.token_end()));
            match kind {
                Kind::SingleLineCommentTrivia | Kind::MultiLineCommentTrivia => {
                    spans.push((start, end, RegionKind::Comment));
                    continue;
                }
                Kind::WhitespaceTrivia | Kind::NewLineTrivia => continue,
                Kind::StringLiteral
                | Kind::NoSubstitutionTemplateLiteral
                | Kind::TemplateTail
                | Kind::TemplateMiddle => spans.push((start, end, RegionKind::String)),
                Kind::TemplateHead => {
                    spans.push((start, end, RegionKind::String));
                    templates.push(depth);
                }
                Kind::OpenBraceToken => depth += 1,
                Kind::CloseBraceToken => depth -= 1,
                _ => {}
            }
            // a substitution ends a template middle with "}", which the rescan consumed as part of the literal
            if kind == Kind::TemplateMiddle {
                continue;
            }
            prev = kind;
        }
    }
    Regions::from_spans(spans)
}

fn string_node(t: &str) -> bool {
    matches!(
        t,
        "string"
            | "string_literal"
            | "raw_string_literal"
            | "interpreted_string_literal"
            | "char_literal"
            | "character_literal"
            | "concatenated_string"
            | "encapsed_string"
            | "heredoc"
            | "heredoc_body"
            | "text_block"
            | "verbatim_string_literal"
            | "interpolated_string_expression"
            | "template_string"
            | "system_lib_string"
            | "line_string_literal"
            | "multi_line_string_literal"
    )
}

/// Other languages: comment and string nodes of the tree-sitter tree (strings are not descended into).
fn syntax_regions(file: &str, text: &str) -> Regions {
    let lang = language_of(file);
    let Some(name) = lang.filter(|_| is_syntax_language(lang)) else {
        return Regions {
            text_only: true,
            spans: vec![],
        };
    };
    let Ok(parsed) = tree::parse(name, text) else {
        return Regions {
            text_only: true,
            spans: vec![],
        };
    };
    let mut spans = Vec::new();
    fn walk(n: tree::Node, spans: &mut Vec<(usize, usize, RegionKind)>) {
        let t = n.kind();
        let kind = if t.contains("comment") {
            Some(RegionKind::Comment)
        } else if string_node(t) {
            Some(RegionKind::String)
        } else {
            None
        };
        if let Some(k) = kind {
            spans.push((n.start(), n.end(), k));
            return;
        }
        for c in n.children() {
            walk(c, spans);
        }
    }
    walk(parsed.root(), &mut spans);
    Regions::from_spans(spans)
}

/// Region classifier for a file: TS scanner for TS/JS, tree-sitter for the syntax languages, Text otherwise.
pub fn regions_of(file: &str, text: &str) -> Regions {
    if is_typescript_family(language_of(file)) {
        script_regions(file, text)
    } else {
        syntax_regions(file, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lent_value_is_freed_once_also_when_its_borrower_panics() {
        struct Counted(std::rc::Rc<()>);
        let count = std::rc::Rc::new(());
        let lent = Lent::new(Box::new(Counted(count.clone())));
        // SAFETY: the reference ends in this statement
        assert_eq!(std::rc::Rc::strong_count(unsafe { &lent.get().0 }), 2);
        drop(lent);
        assert_eq!(std::rc::Rc::strong_count(&count), 1);
        let held = count.clone();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let lent = Lent::new(Box::new(Counted(held)));
            // SAFETY: the reference ends in this statement
            let n = std::rc::Rc::strong_count(unsafe { &lent.get().0 });
            panic!("{n} hold it");
        }));
        assert!(panicked.is_err());
        assert_eq!(std::rc::Rc::strong_count(&count), 1);
    }

    #[test]
    fn script_regions_tell_code_comments_and_strings_apart_in_utf16_offsets() {
        let text = "const a = `é${b /* c */}🙂`; // d";
        let r = regions_of("a.ts", text);
        let kind = |s: &str| {
            let at = text.find(s).unwrap();
            r.kind_at(text[..at].encode_utf16().count())
        };
        assert_eq!(kind("const"), RegionKind::Code);
        assert_eq!(kind("é"), RegionKind::String);
        assert_eq!(kind("b /*"), RegionKind::Code);
        assert_eq!(kind("c */"), RegionKind::Comment);
        assert_eq!(kind("🙂"), RegionKind::String);
        assert_eq!(kind("// d"), RegionKind::Comment);
    }
}
