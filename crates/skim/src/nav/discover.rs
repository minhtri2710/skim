//! Finds a name or text: symbols, then file paths, then matching lines classified as code, comment or string
//! (src/nav/discover.ts).

use super::context::{NavContext, symbol_evidence};
use super::files::{in_scope, normalize_scope, split_lines, workspace_files};
use super::regions::{RegionKind, regions_of};
use super::route::{Class, Route, Strategy, text_class};
use crate::error::{Result, target};
use crate::scan::conceal::{Concealer, Files};
use crate::slice::query::{SymbolHit, ranked_symbols, symbol_hit};
use crate::slice::target::{
    declared_term, display_target, edit_distance, line_target, parse_target, resolve_target,
    resolve_term,
};
use skim_core::js::{self, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::SymbolFact;
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, Section, obj};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DiscoverIn {
    Code,
    Comments,
    Strings,
    All,
}

impl DiscoverIn {
    pub fn name(self) -> &'static str {
        match self {
            DiscoverIn::Code => "code",
            DiscoverIn::Comments => "comments",
            DiscoverIn::Strings => "strings",
            DiscoverIn::All => "all",
        }
    }

    fn wants(self, r: RegionKind) -> bool {
        match self {
            DiscoverIn::All => true,
            DiscoverIn::Code => r == RegionKind::Code,
            DiscoverIn::Comments => r == RegionKind::Comment,
            DiscoverIn::Strings => r == RegionKind::String,
        }
    }
}

pub struct DiscoverOptions<'a> {
    pub within: DiscoverIn,
    pub regex: bool,
    pub scope: &'a str,
    /// The consent of --embed: symbols are also ranked by meaning (embed::hybrid_symbols).
    pub embed: Option<&'a crate::embed::Embedder>,
}

const SYMBOLS: usize = 20;
const FILES: usize = 20;
const TEXT: usize = 100;
const PER_FILE: usize = 10;
const MAX_LINE: usize = 200;

struct TextHit {
    target: String,
    file: String,
    line: usize,
    region: RegionKind,
    text: String,
}

fn matcher(query: &str, regex: bool) -> Result<JsRegex> {
    // smart case: case-sensitive only when the query has an uppercase letter
    let flags = if skim_core::re!(r"[A-Z]").test(query) {
        "g"
    } else {
        "gi"
    };
    if !regex {
        return Ok(JsRegex::new(
            &skim_core::re!(r"[.*+?^\${}()|\[\]\\]")
                .replace_with(query, |m| format!("\\{}", m.get(0).unwrap_or_default())),
            flags,
        )
        .expect("escaped query"));
    }
    JsRegex::new(query, flags).or_else(|e| target(format!("invalid --regex pattern: {e}")))
}

fn clip(text: &str) -> String {
    let t = js::trim(text);
    if js::utf16_len(t) > MAX_LINE {
        format!("{}...", js::slice_utf16(t, 0, MAX_LINE))
    } else {
        t.to_string()
    }
}

pub struct Discovery {
    pub packet: Packet,
    pub symbols: Vec<SymbolHit>,
    pub has_matches: bool,
}

pub fn discover(ctx: &NavContext, query: &str, opts: &DiscoverOptions) -> Result<Discovery> {
    if query.is_empty() {
        return target("discover needs a non-empty query");
    }
    let re = matcher(query, opts.regex)?;
    let files: Vec<String> = workspace_files(ctx.workspace)?
        .into_iter()
        .filter(|f| in_scope(f, opts.scope))
        .collect();
    let mut truncated = false;
    let name_search = matches!(opts.within, DiscoverIn::All | DiscoverIn::Code);
    let term = if name_search && !opts.regex {
        declared_term(ctx.store, ctx.workspace, query)?
    } else {
        None
    };
    let (mut route, direct) = route(ctx, query, opts, term.is_some())?;

    let mut semantic: Option<crate::embed::Semantic> = None;
    let (shown_symbols, symbol_total) = if let Some(s) = &direct {
        (vec![symbol_hit(s)], 1)
    } else if !name_search {
        (vec![], 0)
    } else if opts.regex {
        regex_symbols(ctx, &re, opts.scope)?
    } else if let Some(e) = opts.embed {
        let s = crate::embed::hybrid_symbols(
            ctx.store,
            &ctx.workspace.root,
            query,
            &normalize_scope(opts.scope),
            e,
            SYMBOLS,
        )?;
        let shown = (s.hits.iter().map(symbol_hit).collect(), s.total);
        // ranked by text alone: the first caveat says why the vectors were not used
        if s.data
            .as_object()
            .and_then(|o| o.get("ranking"))
            .and_then(Value::as_str)
            == Some("text")
        {
            route = route.fallback(s.caveats.first().cloned().unwrap_or_default());
        }
        semantic = Some(s);
        shown
    } else {
        let (h, t) = ranked_symbols(ctx.store, query, SYMBOLS as i64, opts.scope)?;
        (h, t as usize)
    };
    if symbol_total > shown_symbols.len() {
        truncated = true;
    }
    let path_hits: Vec<&String> = if name_search && direct.is_none() {
        files.iter().filter(|f| re.test(f)).collect()
    } else {
        vec![]
    };
    if path_hits.len() > FILES {
        truncated = true;
    }

    let mut text: Vec<TextHit> = Vec::new();
    // made only when a line is cut: the start of a value before a cut is not recognized as one afterwards
    let concealer = std::cell::OnceCell::new();
    let shown = |file: &String, line: &str| -> Result<String> {
        if js::utf16_len(js::trim(line)) <= MAX_LINE {
            return Ok(clip(line));
        }
        if concealer.get().is_none() {
            let _ = concealer.set(Concealer::over(ctx.workspace, ctx.store)?);
        }
        let own = Files::from([file.clone()]);
        Ok(clip(&concealer.get().expect("set above").text(line, &own)?))
    };
    for file in files.iter().filter(|_| direct.is_none()) {
        if text.len() >= TEXT {
            truncated = true;
            break;
        }
        let Some(content) = ctx.sources.scan(file)? else {
            continue;
        };
        if !re.test(&content) {
            continue;
        }
        // a file whose text is shown is the text the index holds
        let content = ctx.sources.verify(file, content)?.text.clone();
        let regions = regions_of(file, &content);
        let units: Vec<u16> = content.encode_utf16().collect();
        let lines = split_lines(file, &content);
        let (mut offset, mut in_file) = (0usize, 0usize);
        for (i, line) in lines.iter().enumerate() {
            let len = js::utf16_len(line);
            let mut from = 0;
            while let Some(m) = re.exec_at(line, from) {
                let region = regions.kind_at(offset + m.start());
                if opts.within.wants(region) {
                    if in_file == PER_FILE || text.len() == TEXT {
                        truncated = true;
                    } else {
                        text.push(TextHit {
                            target: line_target(file, i as i64 + 1, i as i64 + 1),
                            file: file.clone(),
                            line: i + 1,
                            region,
                            text: shown(file, line)?,
                        });
                        in_file += 1;
                    }
                    break;
                }
                from = if m.end() == m.start() {
                    m.end() + 1
                } else {
                    m.end()
                };
            }
            // the offset follows the original line ending: \r\n is two units, any other terminator one
            offset += len
                + if units.get(offset + len) == Some(&13)
                    && units.get(offset + len + 1) == Some(&10)
                {
                    2
                } else {
                    1
                };
        }
    }

    let mut sections: Vec<Section> = Vec::new();
    // a declared term (no symbol has the query as its name): its targets first, each resolved or with why not
    let term_targets = match term {
        Some(t) => resolve_term(ctx.store, ctx.workspace, t)?,
        None => Vec::new(),
    };
    if let Some(t) = term {
        sections.push(
            Section {
                title: format!("Declared term {} ({})", t.phrase, term_targets.len()),
                priority: 3,
                lines: term_targets
                    .iter()
                    .map(|(text, r)| match r {
                        Ok(s) => format!(
                            "{}  [{}] lines {}-{}  (declared-term)",
                            display_target(&s.id),
                            s.kind,
                            s.range.start_line,
                            s.range.end_line
                        ),
                        Err(why) => format!("{text}  (declared-term) {why}"),
                    })
                    .collect(),
                ..Section::default()
            }
            .items(&["term", "targets"], 0, 0..term_targets.len()),
        );
    }
    if !shown_symbols.is_empty() {
        sections.push(
            Section {
                title: format!("Symbols ({symbol_total})"),
                priority: 2,
                lines: shown_symbols
                    .iter()
                    .map(|h| {
                        format!(
                            "{}  [{}{}] lines {}",
                            h.target,
                            h.kind,
                            if h.exported { ", exported" } else { "" },
                            h.lines
                        )
                    })
                    .collect(),
                essential: false,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            }
            .items(&["symbols"], 0, 0..shown_symbols.len()),
        );
    }
    if !path_hits.is_empty() {
        sections.push(
            Section {
                title: format!("Files ({})", path_hits.len()),
                priority: 1,
                lines: path_hits
                    .iter()
                    .take(FILES)
                    .map(|f| f.to_string())
                    .collect(),
                essential: false,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            }
            .items(&["files"], 0, 0..path_hits.len().min(FILES)),
        );
    }
    if !text.is_empty() {
        sections.push(
            Section::new(
                format!("Text ({}{})", text.len(), if truncated { "+" } else { "" }),
                text.iter()
                    .map(|h| format!("{} [{}] {}", h.target, h.region.name(), h.text))
                    .collect(),
            )
            .items(&["text"], 0, 0..text.len()),
        );
    }
    let mut next: Vec<NextStep> = Vec::new();
    let mut caveats: Vec<String> = Vec::new();
    if let Some(t) = term {
        caveats.push(format!(
            "\"{query}\" is a term declared in {} (\"{}\"); its targets are declared, not found{}",
            crate::config::RULES_FILE,
            t.phrase,
            t.note
                .as_ref()
                .map_or(String::new(), |n| format!(" (note: {n})"))
        ));
        if let Some((_, Ok(s))) = term_targets.iter().find(|(_, r)| r.is_ok()) {
            next.push(NextStep::new(
                "context",
                vec![("target", Value::str(display_target(&s.id)))],
            ));
        }
    }
    if let Some(s) = &semantic {
        caveats.extend(s.caveats.iter().cloned());
    }
    if truncated {
        caveats.push(format!("results capped ({SYMBOLS} symbols, {FILES} files, {TEXT} lines, {PER_FILE} per file): narrow with --scope or --in"));
    }
    if let Some(h) = shown_symbols.first() {
        next.push(NextStep::new(
            "context",
            vec![("target", Value::str(h.target.clone()))],
        ));
    }
    if let Some(f) = path_hits.first() {
        next.push(NextStep::new(
            "outline",
            vec![("file", Value::str(f.to_string()))],
        ));
    }
    let first_per_file: Vec<&TextHit> = text
        .iter()
        .enumerate()
        .filter(|(i, h)| text.iter().position(|o| o.file == h.file) == Some(*i))
        .map(|(_, h)| h)
        .collect();
    for h in first_per_file.iter().take(3) {
        next.push(NextStep::new(
            "show",
            vec![(
                "targets",
                Value::String(line_target(
                    &h.file,
                    (h.line as i64 - 5).max(1),
                    h.line as i64 + 5,
                )),
            )],
        ));
    }
    if sections.is_empty() {
        sections.push(Section::new("No matches", try_hints(ctx, query, opts)?));
    }
    let mut fields = vec![
        ("query", Value::str(query)),
        ("in", Value::str(opts.within.name())),
        ("regex", Value::Bool(opts.regex)),
        ("scope", Value::str(opts.scope)),
        (
            "symbols",
            Value::Array(shown_symbols.iter().map(|h| h.to_js()).collect()),
        ),
        ("symbolTotal", Value::Number(symbol_total as f64)),
        (
            "files",
            Value::Array(
                path_hits
                    .iter()
                    .take(FILES)
                    .map(|f| Value::str(f.to_string()))
                    .collect(),
            ),
        ),
        (
            "text",
            Value::Array(
                text.iter()
                    .map(|h| {
                        obj(vec![
                            ("target", Value::str(h.target.clone())),
                            ("file", Value::str(h.file.clone())),
                            ("line", Value::Number(h.line as f64)),
                            ("region", Value::str(h.region.name())),
                            ("text", Value::str(h.text.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("truncated", Value::Bool(truncated)),
    ];
    if let Some(s) = semantic {
        fields.push(("semantic", s.data));
    }
    if let Some(t) = term {
        fields.push((
            "term",
            obj(vec![
                ("phrase", Value::str(t.phrase.clone())),
                ("source", Value::str("declared-term")),
                (
                    "targets",
                    Value::Array(
                        term_targets
                            .iter()
                            .map(|(text, r)| match r {
                                Ok(s) => obj(vec![
                                    ("declared", Value::str(text.clone())),
                                    ("target", Value::str(display_target(&s.id))),
                                ]),
                                Err(why) => obj(vec![
                                    ("declared", Value::str(text.clone())),
                                    ("error", Value::str(why.clone())),
                                ]),
                            })
                            .collect(),
                    ),
                ),
            ]),
        ));
    }
    let data = obj(fields);
    let mut packet = Packet {
        title: format!(
            "discover \"{query}\"{}{}",
            if opts.within == DiscoverIn::All {
                String::new()
            } else {
                format!(" in {}", opts.within.name())
            },
            if opts.scope.is_empty() {
                String::new()
            } else {
                format!(" under {}", opts.scope)
            }
        ),
        sections,
        evidence: shown_symbols
            .iter()
            .map(|h| symbol_evidence(&h.target[..h.target.rfind(':').unwrap_or(h.target.len())]))
            .chain(term.map(|_| EvidenceSource::new("declared-term", 1.0)))
            .collect(),
        caveats,
        next,
        data,
    };
    route.annotate(&mut packet);
    Ok(Discovery {
        packet,
        has_matches: term_targets.iter().any(|(_, r)| r.is_ok())
            || !shown_symbols.is_empty()
            || !path_hits.is_empty()
            || !text.is_empty(),
        symbols: shown_symbols,
    })
}

/// How discover answers: a target in an indexed file under scope is that one symbol (direct: nothing else is searched);
/// anything else is searched, by regex, with --embed also by meaning, a declared term beside the ranked search, or the
/// ranked search alone (lexical), the class saying what the query is.
fn route(
    ctx: &NavContext,
    query: &str,
    opts: &DiscoverOptions,
    term: bool,
) -> Result<(Route, Option<SymbolFact>)> {
    if opts.regex {
        return Ok((Route::new(Class::Regex, Strategy::Regex), None));
    }
    let named = |class| {
        if term {
            Route::new(Class::Term, Strategy::Term)
        } else if opts.embed.is_some() {
            Route::new(class, Strategy::Semantic)
        } else {
            Route::new(class, Strategy::Lexical)
        }
    };
    let file = query
        .contains(':')
        .then(|| parse_target(query, ctx.workspace).ok())
        .flatten()
        .map(|t| t.file);
    let Some(file) = file.filter(|f| workspace_files(ctx.workspace).is_ok_and(|w| w.contains(f)))
    else {
        return Ok((named(text_class(query)), None));
    };
    let searched = named(Class::Target);
    if ctx.store.get_file(&file)?.is_none() {
        return Ok((
            searched.fallback(format!(
                "{file} has no indexed symbols: show reads its lines"
            )),
            None,
        ));
    }
    if !matches!(opts.within, DiscoverIn::All | DiscoverIn::Code) {
        return Ok((
            searched.fallback(format!(
                "--in {} searches lines, not symbols",
                opts.within.name()
            )),
            None,
        ));
    }
    match resolve_target(ctx.store, ctx.workspace, query) {
        Ok(r) if in_scope(&r.symbol.file, opts.scope) => {
            Ok((Route::new(Class::Target, Strategy::Direct), Some(r.symbol)))
        }
        Ok(r) => Ok((
            searched.fallback(format!(
                "{} lies outside the scope {}",
                display_target(&r.symbol.id),
                opts.scope
            )),
            None,
        )),
        Err(crate::error::Error::Target(why)) => Ok((searched.fallback(why), None)),
        Err(e) => Err(e),
    }
}

/// Symbols under scope whose name re matches: the first in source order up to the cap, and how many in all.
fn regex_symbols(ctx: &NavContext, re: &JsRegex, scope: &str) -> Result<(Vec<SymbolHit>, usize)> {
    let (mut ids, mut total) = (Vec::new(), 0usize);
    for (id, name) in ctx.store.symbol_names(&normalize_scope(scope))? {
        if !re.test(&name) {
            continue;
        }
        total += 1;
        if ids.len() < SYMBOLS {
            ids.push(id);
        }
    }
    let by_id = ctx.store.symbols_with_ids(&ids)?;
    Ok((
        ids.iter()
            .filter_map(|id| by_id.iter().find(|s| &s.id == id))
            .map(symbol_hit)
            .collect(),
        total,
    ))
}

/// Recovery hints for zero matches: widen the search, or the nearest symbol names.
fn try_hints(ctx: &NavContext, query: &str, opts: &DiscoverOptions) -> Result<Vec<String>> {
    let mut hints: Vec<String> = Vec::new();
    let mut flag_parts: Vec<String> = Vec::new();
    if opts.regex {
        flag_parts.push("--regex".into());
    }
    if opts.within != DiscoverIn::All {
        flag_parts.push(format!("--in {}", opts.within.name()));
    }
    if !opts.scope.is_empty() {
        flag_parts.push(format!("--scope {}", opts.scope));
    }
    let flags = flag_parts.join(" ");
    let in_flag = if opts.within != DiscoverIn::All {
        format!(" --in {}", opts.within.name())
    } else {
        String::new()
    };
    if !opts.scope.is_empty() {
        hints.push(format!(
            "skim discover '{query}'{in_flag}   (without --scope)"
        ));
    }
    if opts.within != DiscoverIn::All {
        hints.push(format!(
            "skim discover '{query}'{}   (--in all)",
            if opts.scope.is_empty() {
                String::new()
            } else {
                format!(" --scope {}", opts.scope)
            }
        ));
    }
    let mut words: Vec<String> = word_split(query)
        .into_iter()
        .filter(|w| js::utf16_len(w) >= 3)
        .collect();
    if !opts.regex && words.len() > 1 {
        words.sort_by_key(|w| std::cmp::Reverse(js::utf16_len(w)));
        hints.push(format!(
            "skim discover '{}'   (one word of the query)",
            words[0]
        ));
    }
    let max = 2.max(js::utf16_len(query) / 3);
    let mut near: Vec<(String, usize)> = ctx
        .store
        .distinct_symbol_names()?
        .into_iter()
        .map(|n| {
            let d = edit_distance(query, &n);
            (n, d)
        })
        .filter(|x| x.1 <= max)
        .collect();
    near.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| js::cmp_utf16(&a.0, &b.0)));
    for (n, _) in near.into_iter().take(3) {
        hints.push(format!("skim discover {n}   (similar symbol name)"));
    }
    let qlen = js::utf16_len(query);
    if !opts.regex && qlen >= 6 {
        hints.push(format!(
            "skim discover '{}'   (a prefix of the query)",
            js::slice_utf16(query, 0, qlen.div_ceil(2))
        ));
    }
    hints.push("skim overview   (languages, directories and entry points of the workspace)".into());
    let shown = if opts.regex {
        format!("/{query}/")
    } else {
        format!("\"{query}\"")
    };
    let mut out = vec![
        format!(
            "no symbol, path or text matches {shown}{}",
            if flags.is_empty() {
                String::new()
            } else {
                format!(" with {flags}")
            }
        ),
        "Try:".to_string(),
    ];
    out.extend(hints.into_iter().map(|h| format!("  {h}")));
    Ok(out)
}

/// query.split(/[\s_.:/-]+|(?<=[a-z])(?=[A-Z])/): separators, and the boundary between a lowercase and an uppercase letter.
fn word_split(q: &str) -> Vec<String> {
    let (mut out, mut cur): (Vec<String>, String) = (Vec::new(), String::new());
    let mut prev: Option<char> = None;
    for c in q.chars() {
        if c.is_whitespace() || matches!(c, '_' | '.' | ':' | '/' | '-') {
            out.push(std::mem::take(&mut cur));
        } else {
            if prev.is_some_and(|p| p.is_ascii_lowercase()) && c.is_ascii_uppercase() {
                out.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
        prev = Some(c);
    }
    out.push(cur);
    out
}
