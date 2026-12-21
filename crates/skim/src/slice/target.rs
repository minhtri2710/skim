//! The one user-facing target syntax (src/slice/target.ts): "<relpath>:<qualifiedName>", "<relpath>:<line>" or
//! "<relpath>:<start>-<end>". Internal ids are "<relpath>#<qualifiedName>"; every output prints targets through
//! display_target so they can be pasted back verbatim. Every command and MCP tool resolves through resolve_target, which
//! also takes shorter forms when they name exactly one symbol: an indexed file (its module), a symbol name or
//! qualified name unique in the workspace, and "<relpath>:<name>" naming one symbol of the file. A name no symbol has
//! may still name one: a phrase .skim-rules.yaml declares as a term for one target, else the one symbol whose name
//! equals it once both drop their diacritics. Several matches are an error that lists their canonical targets; none is
//! chosen.

use crate::config::{Term, term_key};
use crate::error::{Error, Result, target};
use crate::npath;
use crate::store::Store;
use crate::store::search::fold;
use crate::workspace::Workspace;
use skim_core::js::{self, Value};
use skim_core::model::{SymbolFact, module_id, symbol_id};
use skim_core::output::packet::{EvidenceSource, Packet, obj};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lines {
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedTarget {
    pub file: String,
    pub name: Option<String>,
    pub lines: Option<Lines>,
}

/// How a target named its symbol.
#[derive(Clone, Debug, PartialEq)]
pub enum Via {
    /// By its file, name, qualified name or lines.
    Named,
    /// By a phrase the project declares as a term for it (the phrase as declared).
    Term(String),
    /// By its name without diacritics, which no other symbol has.
    Folded,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTarget {
    pub symbol: SymbolFact,
    /// Present when the target named lines rather than a symbol.
    pub lines: Option<Lines>,
    pub via: Via,
}

impl ResolvedTarget {
    fn named(symbol: SymbolFact, lines: Option<Lines>) -> Lookup {
        Ok(ResolvedTarget {
            symbol,
            lines,
            via: Via::Named,
        })
    }

    /// States in an answer how text named the symbol when it was not by the symbol's own name: a caveat, the
    /// provenance (declared-term or folded-name) and data.resolvedBy {via, text, phrase?}.
    pub fn annotate(&self, packet: &mut Packet, text: &str) {
        let t = display_target(&self.symbol.id);
        let (source, caveat, phrase) = match &self.via {
            Via::Named => return,
            Via::Term(phrase) => (
                "declared-term",
                format!(
                    "\"{text}\" is the declared term \"{phrase}\" ({}) for {t}",
                    crate::config::RULES_FILE
                ),
                Some(phrase),
            ),
            Via::Folded => (
                "folded-name",
                format!(
                    "\"{text}\" names {t} without its diacritics; no other symbol has that name"
                ),
                None,
            ),
        };
        packet.caveats.insert(0, caveat);
        packet.evidence.push(EvidenceSource::new(source, 1.0));
        if let Value::Object(o) = &mut packet.data {
            let mut fields = vec![("via", Value::str(source)), ("text", Value::str(text))];
            if let Some(p) = phrase {
                fields.push(("phrase", Value::str(p.clone())));
            }
            o.insert("resolvedBy".into(), obj(fields));
        }
    }
}

/// Why a target names no single symbol.
#[derive(Clone, Debug, PartialEq)]
enum Miss {
    /// Several symbols, none chosen: what named them, the first LISTED, and how many in all.
    Ambiguous {
        what: String,
        symbols: Vec<SymbolFact>,
        total: usize,
    },
    /// No symbol, with the targets it may have meant (a renamed or misspelled name).
    Absent {
        message: String,
        candidates: Vec<String>,
    },
    /// Not a target, a file the index lacks, lines outside the file, or a term naming several targets.
    Invalid(String),
}

type Lookup = std::result::Result<ResolvedTarget, Miss>;

impl From<Miss> for Error {
    fn from(m: Miss) -> Error {
        Error::Target(match m {
            Miss::Ambiguous {
                what,
                symbols,
                total,
            } => ambiguous(&what, &symbols, total),
            Miss::Absent { message, .. } | Miss::Invalid(message) => message,
        })
    }
}

const TARGET_HINT: &str =
    "expected <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>";

pub fn display_target(id: &str) -> String {
    if id.starts_with("ext:") || id.starts_with("unresolved:") {
        return id.to_string();
    }
    match id.find('#') {
        None => id.to_string(),
        Some(i) => format!("{}:{}", &id[..i], &id[i + 1..]),
    }
}

pub fn line_target(file: &str, start: i64, end: i64) -> String {
    if end == start {
        format!("{file}:{start}")
    } else {
        format!("{file}:{start}-{end}")
    }
}

/// Logical path of a file argument: absolute paths map through the workspace projects; relative ones are logical
/// already.
pub fn normalize_file(file: &str, ws: &Workspace) -> String {
    let rel = if npath::is_absolute(file) {
        ws.from_absolute(file)
            .unwrap_or_else(|| npath::relative(&ws.root, file))
    } else {
        file.to_string()
    };
    skim_core::re!(r"^(\.\/)+").replace_first(&rel, "")
}

/// Where a target splits into file and name or lines: its last colon, when something is on both sides.
fn split_at(text: &str) -> Option<usize> {
    text.rfind(':').filter(|&i| i > 0 && i != text.len() - 1)
}

pub fn parse_target(text: &str, ws: &Workspace) -> Result<ParsedTarget> {
    let Some(i) = split_at(text) else {
        return target(format!("invalid target \"{text}\": {TARGET_HINT}"));
    };
    let file = normalize_file(&text[..i], ws);
    let rest = &text[i + 1..];
    let Some(m) = skim_core::re!(r"^(\d+)(?:-(\d+))?$").exec(rest) else {
        return Ok(ParsedTarget {
            file,
            name: Some(rest.to_string()),
            lines: None,
        });
    };
    let num = |s: String| s.parse::<f64>().unwrap();
    let start = num(m.get(1).unwrap());
    let end = m.get(2).map_or(start, num);
    if start < 1.0 || end < start {
        return target(format!("invalid line range in \"{text}\""));
    }
    Ok(ParsedTarget {
        file,
        name: None,
        lines: Some(Lines { start, end }),
    })
}

/// Case-insensitive Levenshtein distance over UTF-16 code units.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let x: Vec<u16> = js::to_lower(a).encode_utf16().collect();
    let y: Vec<u16> = js::to_lower(b).encode_utf16().collect();
    let mut prev: Vec<usize> = (0..=y.len()).collect();
    for i in 1..=x.len() {
        let mut cur = vec![i];
        for j in 1..=y.len() {
            cur.push(
                (prev[j] + 1)
                    .min(cur[j - 1] + 1)
                    .min(prev[j - 1] + usize::from(x[i - 1] != y[j - 1])),
            );
        }
        prev = cur;
    }
    prev[y.len()]
}

fn line(n: f64) -> i64 {
    n as i64
}

/// Matches listed by an ambiguity error.
const LISTED: usize = 10;
/// Characters of a signature shown beside an ambiguous target.
const SIGNATURE_CHARS: usize = 80;

/// The qualified name of a symbol id without its overload suffix ("Calc.add@8" is an overload of Calc.add).
fn qualified(id: &str) -> &str {
    &id[id.find('#').map_or(0, |i| i + 1)..]
}

/// "<what> names <n> symbols, none is chosen: pass one of <targets with kind, lines and signature>".
fn ambiguous(what: &str, symbols: &[SymbolFact], total: usize) -> String {
    let listed: Vec<String> = symbols
        .iter()
        .take(LISTED)
        .map(|s| {
            let sig = js::trim(&s.signature);
            let sig = if sig.chars().count() > SIGNATURE_CHARS {
                format!(
                    "{}...",
                    sig.chars().take(SIGNATURE_CHARS).collect::<String>()
                )
            } else {
                sig.to_string()
            };
            format!(
                "{} ({}, lines {}-{}{})",
                display_target(&s.id),
                s.kind,
                s.range.start_line,
                s.range.end_line,
                if sig.is_empty() {
                    String::new()
                } else {
                    format!(": {sig}")
                }
            )
        })
        .collect();
    let more = if total > listed.len() {
        format!("; {} more not listed", total - listed.len())
    } else {
        String::new()
    };
    format!(
        "{what} names {total} symbols, none is chosen: pass one of {}{more}",
        listed.join(", ")
    )
}

/// A symbol with the overloads its qualified name also names ("Calc.add" and "Calc.add@8"): several are ambiguous.
fn with_overloads(store: &Store, symbol: SymbolFact, what: String, via: Via) -> Result<Lookup> {
    let at = format!("{}@", symbol.id);
    let mut overloads: Vec<SymbolFact> = store
        .list_symbols(Some(&symbol.file))?
        .into_iter()
        .filter(|s| s.id.starts_with(&at))
        .collect();
    if overloads.is_empty() {
        return Ok(Ok(ResolvedTarget {
            symbol,
            lines: None,
            via,
        }));
    }
    overloads.insert(0, symbol);
    let total = overloads.len();
    Ok(Err(Miss::Ambiguous {
        what,
        symbols: overloads,
        total,
    }))
}

/// The term a text names: the declared term with its key, when no symbol has the text as its exact name or qualified
/// name (an exact symbol always wins).
pub fn declared_term<'w>(store: &Store, ws: &'w Workspace, text: &str) -> Result<Option<&'w Term>> {
    let key = term_key(text);
    let Some(term) = ws.config.terms.iter().find(|t| t.key() == key) else {
        return Ok(None);
    };
    Ok((store.symbols_named(js::trim(text), "", 1)?.1 == 0).then_some(term))
}

/// What each target of a term names, by the target syntax alone (a term never names another term).
fn term_targets(store: &Store, ws: &Workspace, term: &Term) -> Result<Vec<Lookup>> {
    term.targets
        .iter()
        .map(|t| lookup_named(store, ws, t))
        .collect()
}

/// How a declared term's targets resolve.
pub struct TermStatus {
    pub term: Term,
    /// Each target with the symbol it names, or why it names none.
    pub targets: Vec<(String, std::result::Result<SymbolFact, String>)>,
    /// Several targets of the term name one symbol.
    pub duplicate: bool,
    /// A symbol has the phrase as its exact name or qualified name, so the term never applies.
    pub shadowed_by: Option<String>,
}

impl TermStatus {
    /// ok, or the first problem: shadowed, missing (no symbol, no candidate), stale (no symbol, candidates: renamed or
    /// moved), ambiguous (several symbols) or duplicate.
    pub fn status(&self) -> &'static str {
        if self.shadowed_by.is_some() {
            return "shadowed";
        }
        for (_, r) in &self.targets {
            if let Err(why) = r {
                return if why.starts_with(MISSING) {
                    "missing"
                } else if why.starts_with(STALE) {
                    "stale"
                } else {
                    "ambiguous"
                };
            }
        }
        if self.duplicate { "duplicate" } else { "ok" }
    }
}

const MISSING: &str = "missing: ";
const STALE: &str = "stale: ";

/// Each target of a term with the symbol it names, or why it names none ("missing: ", "stale: " or "ambiguous: "
/// and the resolver's message).
pub type TermTargets = Vec<(String, std::result::Result<SymbolFact, String>)>;

pub fn resolve_term(store: &Store, ws: &Workspace, term: &Term) -> Result<TermTargets> {
    Ok(term
        .targets
        .iter()
        .zip(term_targets(store, ws, term)?)
        .map(|(text, r)| {
            (
                text.clone(),
                match r {
                    Ok(r) => Ok(r.symbol),
                    Err(Miss::Absent {
                        message,
                        candidates,
                    }) => Err(if candidates.is_empty() {
                        format!("{MISSING}{message}")
                    } else {
                        format!("{STALE}{message}")
                    }),
                    Err(m @ Miss::Ambiguous { .. }) => {
                        Err(format!("ambiguous: {}", Error::from(m)))
                    }
                    Err(Miss::Invalid(m)) => Err(format!("{MISSING}{m}")),
                },
            )
        })
        .collect())
}

/// How every declared term resolves against the index, in file order.
pub fn term_statuses(store: &Store, ws: &Workspace) -> Result<Vec<TermStatus>> {
    let mut out = Vec::new();
    for term in &ws.config.terms {
        let targets = resolve_term(store, ws, term)?;
        let ids: Vec<&str> = targets
            .iter()
            .filter_map(|(_, r)| r.as_ref().ok().map(|s| s.id.as_str()))
            .collect();
        let duplicate = (1..ids.len()).any(|i| ids[..i].contains(&ids[i]));
        let phrase = js::trim(&term.phrase);
        let shadowed_by = store
            .symbols_named(phrase, "", 1)?
            .0
            .first()
            .map(|s| display_target(&s.id));
        out.push(TermStatus {
            term: term.clone(),
            targets,
            duplicate,
            shadowed_by,
        });
    }
    Ok(out)
}

/// What a declared term resolves to: its one symbol, or a miss naming the term (several targets, or a target that
/// names no single symbol: run skim terms).
fn by_term(store: &Store, ws: &Workspace, text: &str, term: &Term) -> Result<Lookup> {
    let what = format!(
        "the term \"{}\" ({})",
        term.phrase,
        crate::config::RULES_FILE
    );
    let mut symbols = match term_symbols(store, ws, text, term)? {
        Ok(s) => s,
        Err(message) => return Ok(Err(Miss::Invalid(message))),
    };
    if symbols.len() == 1 {
        let symbol = symbols.pop().expect("one");
        return Ok(Ok(ResolvedTarget {
            symbol,
            lines: None,
            via: Via::Term(term.phrase.clone()),
        }));
    }
    let total = symbols.len();
    Ok(Err(Miss::Ambiguous {
        what,
        symbols,
        total,
    }))
}

/// The distinct symbols of a term's targets, or the error naming the term and its first target that names no single
/// symbol.
pub fn term_symbols(
    store: &Store,
    ws: &Workspace,
    text: &str,
    term: &Term,
) -> Result<std::result::Result<Vec<SymbolFact>, String>> {
    let mut symbols: Vec<SymbolFact> = Vec::new();
    for (t, r) in resolve_term(store, ws, term)? {
        match r {
            Ok(s) => {
                if !symbols.iter().any(|o| o.id == s.id) {
                    symbols.push(s)
                }
            }
            Err(why) => {
                return Ok(Err(format!(
                    "\"{text}\" is the term \"{}\" ({}), whose target \"{t}\" names no single symbol ({why}): fix the term (skim terms lists every term)",
                    term.phrase,
                    crate::config::RULES_FILE
                )));
            }
        }
    }
    Ok(Ok(symbols))
}

/// A target without a file: an indexed file (its module), a name or qualified name exactly one symbol has, a declared
/// term, or a name one symbol has without its diacritics.
fn resolve_bare(store: &Store, ws: &Workspace, text: &str, terms: bool) -> Result<Lookup> {
    let invalid = format!("invalid target \"{text}\": {TARGET_HINT}");
    let file = normalize_file(text, ws);
    if !file.is_empty()
        && let Some(module) = store.get_symbol(&module_id(&file))?
    {
        return Ok(ResolvedTarget::named(module, None));
    }
    let name = js::trim(text);
    if terms
        && !name.is_empty()
        && let Some(term) = declared_term(store, ws, name)?
    {
        return by_term(store, ws, text, term);
    }
    if name.is_empty() || name.contains(':') {
        return Ok(Err(Miss::Invalid(invalid)));
    }
    if name.contains('/') {
        return Ok(Err(Miss::Invalid(format!(
            "\"{file}\" is not an indexed source file"
        ))));
    }
    let (symbols, total) = store.symbols_named(name, "", LISTED as i64)?;
    match total {
        1 => {
            let symbol = symbols.into_iter().next().expect("one");
            with_overloads(store, symbol, format!("\"{name}\""), Via::Named)
        }
        0 => {
            let mut folded = store.symbols_folded(name, "")?;
            match folded.len() {
                0 => {}
                1 => {
                    let symbol = folded.pop().expect("one");
                    return with_overloads(store, symbol, format!("\"{name}\""), Via::Folded);
                }
                n => {
                    folded.truncate(LISTED);
                    return Ok(Err(Miss::Ambiguous {
                        what: format!("\"{name}\" without diacritics"),
                        symbols: folded,
                        total: n,
                    }));
                }
            }
            let (similar, _) = store.search_symbols(&js::to_lower(name), "", 5)?;
            if similar.is_empty() {
                return Ok(Err(Miss::Absent {
                    message: invalid,
                    candidates: vec![],
                }));
            }
            let list: Vec<String> = similar.iter().map(|s| display_target(&s.id)).collect();
            Ok(Err(Miss::Absent {
                message: format!(
                    "{invalid}; no symbol is named \"{name}\"; similar: {}",
                    list.join(", ")
                ),
                candidates: list,
            }))
        }
        n => Ok(Err(Miss::Ambiguous {
            what: format!("\"{name}\""),
            symbols,
            total: n as usize,
        })),
    }
}

/// The symbol a target names. Reads the named symbol or the innermost one around the lines, and the file's module
/// (every indexed source file has one); only a name that does not resolve reads the file's symbols, for candidates.
pub fn resolve_target(store: &Store, ws: &Workspace, text: &str) -> Result<ResolvedTarget> {
    Ok(lookup(store, ws, text, true)??)
}

/// resolve_target without declared terms: what the target syntax alone names.
fn lookup_named(store: &Store, ws: &Workspace, text: &str) -> Result<Lookup> {
    lookup(store, ws, text, false)
}

fn lookup(store: &Store, ws: &Workspace, text: &str, terms: bool) -> Result<Lookup> {
    if split_at(text).is_none() {
        return resolve_bare(store, ws, text, terms);
    }
    let parsed = match parse_target(text, ws) {
        Ok(p) => p,
        Err(e) => return Ok(Err(Miss::Invalid(e.to_string()))),
    };
    if let Some(lines) = parsed.lines {
        if let Some(best) = store.symbol_at(&parsed.file, line(lines.start), line(lines.end))? {
            return Ok(ResolvedTarget::named(best, Some(lines)));
        }
        let Some(module) = store.get_symbol(&module_id(&parsed.file))? else {
            return Ok(Err(Miss::Invalid(format!(
                "\"{}\" is not an indexed source file",
                parsed.file
            ))));
        };
        return Ok(Err(Miss::Invalid(format!(
            "lines {}-{} are outside {} ({} lines)",
            js::number_to_string(lines.start),
            js::number_to_string(lines.end),
            parsed.file,
            module.range.end_line
        ))));
    }
    let name = parsed.name.unwrap();
    if let Some(symbol) = store.get_symbol(&symbol_id(&parsed.file, &name))? {
        return Ok(ResolvedTarget::named(symbol, None));
    }
    let symbols = store.list_symbols(Some(&parsed.file))?;
    if symbols.is_empty() {
        return Ok(Err(Miss::Invalid(format!(
            "\"{}\" is not an indexed source file",
            parsed.file
        ))));
    }
    // a short name: the one symbol of the file with that name, or whose qualified name ends with it; else the one
    // whose name or qualified name is it without diacritics
    let tail = format!(".{name}");
    let base = |s: &SymbolFact| {
        let q = qualified(&s.id);
        q.split_once('@').map_or(q, |(a, _)| a).to_string()
    };
    let candidates = symbols.iter().filter(|s| s.kind != "module");
    let mut short: Vec<&SymbolFact> = candidates
        .clone()
        .filter(|s| s.name == name || base(s).ends_with(&tail))
        .collect();
    let mut via = Via::Named;
    if short.is_empty() {
        let want = fold(&name);
        let folded_tail = format!(".{want}");
        short = candidates
            .clone()
            .filter(|s| *fold(&s.name) == *want || fold(&base(s)).ends_with(folded_tail.as_str()))
            .collect();
        via = Via::Folded;
    }
    match short.len() {
        0 => {}
        1 => {
            return Ok(Ok(ResolvedTarget {
                symbol: short[0].clone(),
                lines: None,
                via,
            }));
        }
        n => {
            let owned: Vec<SymbolFact> = short.into_iter().cloned().collect();
            return Ok(Err(Miss::Ambiguous {
                what: format!("\"{name}\" in {}", parsed.file),
                symbols: owned,
                total: n,
            }));
        }
    }
    let qualified = |s: &SymbolFact| qualified(&s.id).to_string();
    let mut ranked: Vec<(usize, &SymbolFact)> = candidates
        .map(|s| {
            (
                edit_distance(&name, &qualified(s)).min(edit_distance(&name, &s.name)),
                s,
            )
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| js::cmp_utf16(&a.1.id, &b.1.id)));
    let list: Vec<String> = ranked
        .iter()
        .take(5)
        .map(|(_, s)| display_target(&s.id))
        .collect();
    let message = format!(
        "no symbol \"{name}\" in {}{}",
        parsed.file,
        if list.is_empty() {
            String::new()
        } else {
            format!("; candidates: {}", list.join(", "))
        }
    );
    Ok(Err(Miss::Absent {
        message,
        candidates: list,
    }))
}
