//! What an answer shows and the index stores of a hard-coded secret: the text check shows, never the value. Every surface
//! passes its answers through here before a budget or a reuse store sees them, and every fact, finding and cached result
//! passes before it is written. A value is recognized by check's own scanners, whether or not
//! their rules are on; only secrets.allow lets one through.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use super::secrets::{SecretOptions, distinct, env_parts, env_values, is_env_file, scan_secrets};
use super::{ScanHit, iac, redact};
use crate::blast::git::{Revision, Texts, path_map, revision_label};
use crate::cite::{lines_of, stale};
use crate::config::RulesConfig;
use crate::error::{Error, Result};
use crate::git::repo_of;
use crate::nav::files::workspace_files;
use crate::nav::files::{MAX_TEXT_BYTES, text_at};
use crate::ops::Session;
use crate::rules::pattern::{CompiledRule, redacting_rules, redacting_spans, redacts};
use crate::store::OtherFile;
use crate::store::Store;
use crate::workspace::{Workspace, leaves_project};
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{FindingFact, sha256};
use skim_core::output::packet::{Basis, Packet, Section};

const CAVEAT: &str = "recognized secret values are redacted: at most their first 4 characters and their length are shown";
/// Characters before a value that tell its place from another text holding the same characters.
const CONTEXT: usize = 24;
/// Characters of a distinct value that name it where the rest was cut off.
const REMNANT: usize = 12;

fn hits(text: &str, file: &str, allow: &[JsRegex]) -> Vec<ScanHit> {
    scan_secrets(
        file,
        text,
        &SecretOptions {
            severity: "error".into(),
            allow,
        },
    )
}

/// Whether the text holds a value the secret scanner recognizes.
pub fn holds_secret(text: &str) -> bool {
    !hits(text, "text", &[]).is_empty()
}

/// The text with every value the secret scanner recognizes, and allow does not let through, replaced by its redaction.
pub fn redact_secrets(text: &str, allow: &[JsRegex]) -> String {
    redact_but(text, allow, &[])
}

fn redact_but(text: &str, allow: &[JsRegex], names: &[String]) -> String {
    let mut spans = scanned(text, "text", allow);
    spans.retain(|s| !names.iter().any(|n| n == &text[s.at.clone()]));
    spans.sort_by_key(|s| s.at.start);
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for s in spans.iter().filter(|s| !s.at.is_empty()) {
        if s.at.start >= from {
            out.push_str(&text[from..s.at.start]);
            out.push_str(&s.shown);
            from = s.at.end;
        }
    }
    out.push_str(&text[from..]);
    out
}

/// A recognized value of a text: its bytes and what is shown instead.
pub struct Span {
    pub at: Range<usize>,
    pub shown: String,
}

/// The byte offset of a UTF-16 column of a line.
fn byte_at(line: &str, units: usize) -> usize {
    let mut n = 0;
    for (i, c) in line.char_indices() {
        if n >= units {
            return i;
        }
        n += c.len_utf16();
    }
    line.len()
}

/// The values the secret scanner finds, a private key with its body.
fn scanned(text: &str, file: &str, allow: &[JsRegex]) -> Vec<Span> {
    let found = hits(text, file, allow);
    if found.is_empty() {
        return Vec::new();
    }
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let mut out = Vec::new();
    for h in found {
        let get = |k: &str| h.evidence.get(k);
        let (Some(len), Some(shown)) = (
            get("length").and_then(Value::as_f64),
            get("redacted").and_then(Value::as_str),
        ) else {
            continue;
        };
        let start = starts[h.line as usize - 1];
        let line = text[start..].split('\n').next().unwrap_or_default();
        let a = start + byte_at(line, h.col as usize - 1);
        let b = start + byte_at(line, h.col as usize - 1 + len as usize);
        out.push(Span {
            at: a..b,
            shown: shown.to_string(),
        });
        if h.rule_id == "secrets:private-key" {
            let body = &text[b..];
            // without its end line only the line that starts the key is known to belong to it
            let end = body.find("-----END").unwrap_or(0);
            let mut at = b;
            for l in body[..end].split_inclusive('\n') {
                let value = l.trim();
                if !value.is_empty() {
                    let from = at + (l.len() - l.trim_start().len());
                    out.push(Span {
                        at: from..from + value.len(),
                        shown: format!("...[{} chars]", js::utf16_len(value)),
                    });
                }
                at += l.len();
            }
        }
    }
    out
}

/// A recognized value on one line, with the text it stands in.
struct Secret {
    value: String,
    shown: String,
    /// The line up to the value, without indentation.
    before: String,
    /// The end of the text up to the value, white space collapsed, as a signature shows it.
    joined: String,
    /// The whole line without indentation.
    line: String,
    distinct: bool,
}

/// What is known of the secrets of one text.
#[derive(Default)]
struct Known {
    /// The lines holding one, by number: the text and what is shown of it.
    lines: HashMap<usize, (String, String)>,
    secrets: Vec<Secret>,
    /// Those concealed wherever they stand, in any file.
    values: Vec<String>,
}

fn tail(s: &str, n: usize) -> String {
    let len = s.chars().count();
    s.chars().skip(len.saturating_sub(n)).collect()
}

impl Known {
    fn new(file: &str, text: &str, mut spans: Vec<Span>) -> Known {
        // of overlapping values the longest is shown
        spans.sort_by_key(|s| (std::cmp::Reverse(s.at.len()), s.at.start));
        let mut kept: Vec<Span> = Vec::new();
        for s in spans {
            if !kept
                .iter()
                .any(|k| s.at.start < k.at.end && k.at.start < s.at.end)
            {
                kept.push(s);
            }
        }
        kept.sort_by_key(|s| s.at.start);
        let mut out = Known::default();
        if kept.is_empty() {
            return out;
        }
        let mut start = 0;
        for (i, line) in lines_of(file, text).into_iter().enumerate() {
            let end = start + line.len();
            let mut shown = String::new();
            let mut from = start;
            for s in kept.iter().filter(|s| s.at.start < end && start < s.at.end) {
                let a = s.at.start.max(start);
                let b = s.at.end.min(end);
                let part = if s.at.start >= start {
                    s.shown.as_str()
                } else {
                    "..."
                };
                shown.push_str(&text[from..a]);
                shown.push_str(part);
                from = b;
                // a further line of a value over several lines: without its indentation
                let a = a + (text[a..b].len() - text[a..b].trim_start().len());
                let value = &text[a..b];
                let bare = value.trim_matches(['"', '\'', '`']);
                let mut near = a.saturating_sub(400);
                while !text.is_char_boundary(near) {
                    near += 1;
                }
                let mut joined = js::collapse_ws(&text[near..a]);
                if text[..a].ends_with(char::is_whitespace) {
                    joined.push(' ');
                }
                out.secrets.push(Secret {
                    value: value.to_string(),
                    shown: part.to_string(),
                    before: line[..a - start].trim_start().to_string(),
                    joined: tail(&joined, CONTEXT),
                    line: line.trim().to_string(),
                    distinct: distinct(bare),
                });
                if bare != value && distinct(bare) {
                    out.secrets.push(Secret {
                        value: bare.to_string(),
                        shown: redact(bare),
                        before: String::new(),
                        joined: String::new(),
                        line: String::new(),
                        distinct: true,
                    });
                }
            }
            if from > start {
                shown.push_str(&text[from..end]);
                out.lines.insert(i + 1, (line, shown));
            }
            let rest = &text[end..];
            start = end
                + if rest.starts_with("\r\n") {
                    2
                } else {
                    rest.chars().next().map_or(0, char::len_utf8)
                };
        }
        out
    }
}

fn word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn is_cut(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with("...") || rest.starts_with('…')
}

/// How many bytes of s are the start of value.
fn common(s: &str, value: &str) -> usize {
    s.char_indices()
        .zip(value.chars())
        .find(|((_, a), b)| a != b)
        .map_or(s.len().min(value.len()), |((i, _), _)| i)
}

impl Secret {
    /// The bytes of s from at on that are this value, whole or cut off.
    fn here(&self, s: &str, at: usize) -> Option<usize> {
        let rest = &s[at..];
        if rest.starts_with(&self.shown) {
            return None;
        }
        let n = common(rest, &self.value);
        let whole = n == self.value.len()
            && !(word(self.value.chars().next_back()) && word(rest[n..].chars().next()));
        (whole || n > 0 && is_cut(&rest[n..]) || self.distinct && rest[..n].chars().count() > 4)
            .then_some(n)
    }

    /// Where s holds the value and the text around it is the text around the value in its file.
    fn in_context(&self, s: &str) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        if self.line.is_empty() {
            return out;
        }
        // a value alone on its line: only that line is the place
        if !self.before.contains(|c: char| c.is_alphanumeric()) {
            let full = s.strip_suffix("...").unwrap_or(s);
            let at = if s.ends_with(&self.line) {
                Some(s.len() - self.line.len())
            } else if full.len() < s.len() {
                full.char_indices().map(|(i, _)| i).find(|i| {
                    full.len() - i > self.before.len() + 7 && self.line.starts_with(&full[*i..])
                })
            } else {
                None
            };
            if let Some(at) = at.filter(|at| !word(s[..*at].chars().next_back())) {
                let from = at + self.before.len();
                if let Some(n) = self.here(s, from) {
                    out.push(from..from + n);
                    return out;
                }
            }
        }
        let Some(first) = self.value.chars().next() else {
            return out;
        };
        let mut from = 0;
        while let Some(at) = s[from..].find(first).map(|i| i + from) {
            from = at + first.len_utf8();
            if let Some(n) = self.here(s, at)
                && (self.follows(&s[..at], &self.before) || self.follows(&s[..at], &self.joined))
            {
                out.push(at..at + n);
                from = at + n;
            }
        }
        out
    }

    /// Whether what stands before a value is the end of the text before it in its file: a part of a line, an
    /// expression in it, shows less than the whole.
    fn follows(&self, shown: &str, before: &str) -> bool {
        let same: String = shown
            .chars()
            .rev()
            .zip(before.chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a)
            .collect();
        same.contains(|c: char| c.is_alphanumeric())
            && (same.chars().count() >= 4
                || same.len() == shown.len()
                || same.len() == before.len())
    }
}

/// s with these parts replaced; of parts that overlap the first is shown for all.
fn replaced(s: &str, mut parts: Vec<(Range<usize>, &str)>) -> String {
    parts.sort_by_key(|(at, _)| (at.start, std::cmp::Reverse(at.end)));
    let mut out = String::with_capacity(s.len());
    let mut from = 0;
    for (at, shown) in parts {
        if at.start >= from {
            out.push_str(&s[from..at.start]);
            out.push_str(shown);
        }
        from = from.max(at.end);
    }
    out.push_str(&s[from..]);
    out
}

/// s without a distinct value, wherever it stands, also where its end was cut off.
fn anywhere(mut s: String, value: &str) -> String {
    if s.contains(value) {
        s = s.replace(value, &redact(value));
    }
    // longer than what a redaction shows, so a redacted value is not taken for a cut one
    let head: String = value.chars().take(REMNANT).collect();
    let mut from = 0;
    while let Some(i) = s[from..].find(&head).map(|i| i + from) {
        let n = common(&s[i..], value);
        from = i + n;
        if is_cut(&s[from..]) {
            let shown = redact(value);
            s.replace_range(i..from, &shown);
            from = i + shown.len();
        }
    }
    s
}

/// What a workspace counts as a secret.
struct Eye {
    allow: Vec<JsRegex>,
    config: RulesConfig,
    rules: OnceLock<std::result::Result<Vec<CompiledRule>, String>>,
}

fn setting(config: &RulesConfig) -> Value {
    let of = config.get("secrets").as_object();
    of.and_then(|o| o.get("allow"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// A digest of the settings that decide what is concealed: what was stored under others is stored again.
pub fn policy(ws: &Workspace) -> String {
    let config = ws.concealing.as_ref().map_or(&ws.config, |c| &c.config);
    sha256(&format!(
        "[{},{},{}]",
        crate::index::EXTRACTOR_VERSION,
        setting(config).to_json(),
        Value::Array(
            config
                .get("patterns")
                .as_array()
                .unwrap_or_default()
                .iter()
                .filter(|p| redacts(p))
                .cloned()
                .collect()
        )
        .to_json()
    ))
}

/// A digest of the policy and the values concealed everywhere, to tell whether an index was made for the same.
pub fn digest(ws: &Workspace, values: &[String]) -> String {
    sha256(&format!(
        "skim values\0{}\0{}",
        policy(ws),
        values.join("\0")
    ))
}

/// What to say of files that may hold secrets and are not read.
pub fn unread(ws: &Workspace, files: &[OtherFile]) -> Option<String> {
    let names: Vec<String> = files
        .iter()
        .filter(|f| f.unread)
        .map(|f| {
            let why = if leaves_project(ws, &f.path) {
                " (a link out of the project)"
            } else if f.size > MAX_TEXT_BYTES as f64 {
                " (over 1 MB)"
            } else {
                ""
            };
            format!("{}{why}", f.path)
        })
        .collect();
    (!names.is_empty()).then(|| {
        let more = names.len().saturating_sub(5);
        format!(
            "cannot be read: {}{}; a secret declared only there is not redacted in other files",
            names[..names.len() - more].join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        )
    })
}

impl Eye {
    fn of(ws: &Workspace) -> Result<Eye> {
        let config = ws.concealing.as_ref().map_or(&ws.config, |c| &c.config);
        let allow = setting(config)
            .as_array()
            .unwrap_or_default()
            .iter()
            .filter_map(Value::as_str)
            .map(|r| JsRegex::new(r, ""))
            .collect::<std::result::Result<_, String>>()?;
        Ok(Eye {
            allow,
            config: config.clone(),
            rules: OnceLock::new(),
        })
    }

    fn know(&self, file: &str, text: &str) -> Result<Known> {
        let mut spans = scanned(text, file, &self.allow);
        let mut values: Vec<String> = spans.iter().map(|s| text[s.at.clone()].into()).collect();
        // the short last line of a key names nothing elsewhere
        values.retain(|v| js::utf16_len(v) >= 16);
        let allowed = |v: &str| self.allow.iter().any(|re| re.test(v));
        if is_env_file(file) {
            for part in env_values(text) {
                let value = text[part.at.clone()].trim_matches(['"', '\'']);
                if value.is_empty() || allowed(value) {
                    continue;
                }
                values.extend(env_parts(value).into_iter().filter(|v| !allowed(v)));
                let shown = if part.comment {
                    format!("...[{} chars]", js::utf16_len(value))
                } else {
                    redact(value)
                };
                spans.push(Span { at: part.at, shown });
            }
        }
        if iac::is_dockerfile(file) {
            spans.extend(iac::dockerfile_secrets(text, &allowed));
        }
        let rules = self
            .rules
            .get_or_init(|| redacting_rules(&self.config))
            .as_ref()
            .map_err(|e| Error::Other(e.clone()))?;
        spans.extend(
            redacting_spans(rules, file, text)?
                .into_iter()
                .filter(|at| !allowed(text[at.clone()].trim_matches(['"', '\'', '`'])))
                .map(|at| Span {
                    shown: redact(&text[at.clone()]),
                    at,
                }),
        );
        let mut known = Known::new(file, text, spans);
        let distinct = known.secrets.iter().filter(|s| s.distinct);
        values.extend(distinct.map(|s| s.value.clone()));
        known.values = values;
        Ok(known)
    }
}

/// Longest first, each once.
fn ordered(mut values: Vec<String>) -> Vec<String> {
    values.sort_by_key(|v| (std::cmp::Reverse(v.len()), v.clone()));
    values.dedup();
    values
}

/// The secrets of the files of an index run, by file; one that is not in it holds none.
#[derive(Default)]
pub struct Learnt(HashMap<String, Known>);

impl Learnt {
    /// Reads files, each with the content hash it must have; None when one has another text by now.
    pub fn read(ws: &Workspace, files: &[(String, String)]) -> Result<Option<Learnt>> {
        let eye = Eye::of(ws)?;
        let found = crate::par::map(files, |(file, hash)| -> Result<Option<Known>> {
            let abs = ws.abs_path(file)?;
            match crate::fsx::read_utf8(Path::new(&abs)) {
                Ok(text) if sha256(&text) == *hash => eye.know(file, &text).map(Some),
                _ => Ok(None),
            }
        });
        let mut out = HashMap::new();
        for ((file, _), known) in files.iter().zip(found) {
            let Some(known) = known? else {
                return Ok(None);
            };
            if !known.secrets.is_empty() {
                out.insert(file.clone(), known);
            }
        }
        Ok(Some(Learnt(out)))
    }

    /// Adds what files hold that are not indexed, as they are now. For each whether that is a value concealed in every
    /// file, None when it cannot be read.
    pub fn read_others(&mut self, ws: &Workspace, files: &[&str]) -> Result<Vec<Option<bool>>> {
        let eye = Eye::of(ws)?;
        let found = crate::par::map(files, |file| -> Result<Option<Known>> {
            if leaves_project(ws, file) {
                return Ok(None);
            }
            match text_at(Path::new(&ws.abs_path(file)?)) {
                Ok(Some(text)) => eye.know(file, &text).map(Some),
                // too large or binary: check skips it too, but an env file is known to declare values
                Ok(None) => Ok((!is_env_file(file)).then(Known::default)),
                // it is gone: the next run no longer finds it
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(Known::default())),
                Err(_) => Ok(None),
            }
        });
        let mut out = Vec::new();
        for (file, known) in files.iter().zip(found) {
            let known = known?;
            out.push(known.as_ref().map(|k| !k.values.is_empty()));
            if let Some(known) = known.filter(|k| !k.values.is_empty()) {
                self.0.insert(file.to_string(), known);
            }
        }
        Ok(out)
    }

    pub fn extend(&mut self, other: Learnt) {
        self.0.extend(other.0);
    }

    /// See digest.
    pub fn digest(&self, ws: &Workspace) -> String {
        digest(ws, &self.every_value(ws))
    }

    fn every_value(&self, ws: &Workspace) -> Vec<String> {
        let mut values: Vec<String> = self.0.values().flat_map(|k| k.values.clone()).collect();
        values.extend(ws.concealing.iter().flat_map(|c| c.values.clone()));
        ordered(values)
    }

    pub fn holds(&self, file: &str) -> bool {
        self.0.contains_key(file)
    }

    /// The values of a file that are concealed wherever they stand.
    pub fn values(&self, file: &str) -> &[String] {
        self.0.get(file).map_or(&[], |k| &k.values)
    }

    /// What is shown of a line of a file, by its number.
    pub fn line<'s>(&'s self, file: &str, n: usize, line: &'s str) -> &'s str {
        self.0
            .get(file)
            .and_then(|k| k.lines.get(&n))
            .filter(|(text, _)| text == line)
            .map_or(line, |(_, shown)| shown)
    }
}

/// Conceals the secrets of one session's answers.
pub struct Concealer<'a> {
    pub ws: &'a Workspace,
    pub store: &'a Store,
    files: HashSet<String>,
    eye: Eye,
    /// Names of symbols the store does not hold yet.
    pub names: HashSet<String>,
    known: RefCell<HashMap<String, Rc<Vec<Known>>>>,
    /// The distinct values of the indexed files: a constant's value is shown where it is used, in any file.
    values: OnceCell<(Vec<String>, Option<Error>)>,
}

pub type Files = BTreeSet<String>;

impl<'a> Concealer<'a> {
    pub fn new(session: &'a Session) -> Result<Concealer<'a>> {
        Self::over(&session.workspace, &session.store)
    }

    pub fn over(ws: &'a Workspace, store: &'a Store) -> Result<Concealer<'a>> {
        Ok(Concealer {
            ws,
            store,
            files: workspace_files(ws)?.into_iter().collect(),
            eye: Eye::of(ws)?,
            names: HashSet::new(),
            known: RefCell::default(),
            values: OnceCell::new(),
        })
    }

    /// For what an index run stores of these files: their secrets are learnt, and the store may hold older ones.
    pub fn storing<'f>(
        ws: &'a Workspace,
        store: &'a Store,
        files: impl Iterator<Item = &'f String>,
        learnt: Learnt,
    ) -> Result<Concealer<'a>> {
        let c = Self::over(ws, store)?;
        let _ = c.values.set((learnt.every_value(ws), None));
        {
            let mut known = c.known.borrow_mut();
            known.extend(files.map(|f| (f.clone(), Rc::default())));
            known.extend(learnt.0.into_iter().map(|(f, k)| (f, Rc::new(vec![k]))));
        }
        Ok(c)
    }

    /// The secrets of a workspace file as the index holds it; none for one that does not exist.
    fn of(&self, file: &str) -> Result<Rc<Vec<Known>>> {
        if let Some(k) = self.known.borrow().get(file) {
            return Ok(k.clone());
        }
        let mut out = Vec::new();
        let indexed = self.store.get_file(file)?;
        let abs = self.ws.abs_path(file).ok();
        if let Some(abs) = abs.filter(|a| Path::new(a).is_file()) {
            let bytes = match std::fs::read(abs) {
                Ok(b) => b,
                // no answer quotes it; that its values are not known is a caveat of the answer
                Err(_) if indexed.is_none() => Vec::new(),
                Err(_) => return Err(stale(file, "cannot be read")),
            };
            // check scans no binary file and no answer quotes one
            let binary = indexed.is_none() && bytes.contains(&0);
            let text = if binary {
                String::new()
            } else {
                String::from_utf8(bytes)
                    .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
            };
            if indexed
                .as_ref()
                .is_some_and(|f| f.content_hash != sha256(&text))
            {
                return Err(stale(file, "changed since it was indexed"));
            }
            // the index says which of its files hold one
            if indexed.is_none_or(|f| f.secrets) {
                out.push(self.eye.know(file, &text)?);
            }
        }
        let out = Rc::new(out);
        self.known
            .borrow_mut()
            .insert(file.to_string(), out.clone());
        Ok(out)
    }

    /// Adds the secrets files had in other revisions.
    pub fn learn(&self, revisions: &[Revision], files: &Files) -> Result<()> {
        if revisions.iter().all(|r| *r == Revision::Worktree) {
            return Ok(());
        }
        let repo = repo_of(&self.ws.root)?;
        let paths = path_map(self.ws, &repo);
        let git = Default::default();
        for rev in revisions.iter().filter(|r| **r != Revision::Worktree) {
            let texts = Texts::new(
                &repo,
                &paths,
                rev,
                files.iter().map(String::as_str).collect(),
                &git,
            );
            for f in files {
                if let Some(text) = texts.peek(f) {
                    let had = self.of(f)?;
                    let mut all = vec![self.eye.know(f, &text)?];
                    // lines are cited of the current text only
                    all[0].lines.clear();
                    let mut known = self.known.borrow_mut();
                    known.remove(f);
                    all.extend(Rc::try_unwrap(had).unwrap_or_default());
                    known.insert(f.clone(), Rc::new(all));
                }
            }
        }
        Ok(())
    }

    /// Also conceals what these files held at a commit.
    pub fn also_at(&self, commit: &str, files: &[String]) -> Result<()> {
        self.learn(
            &[Revision::Commit(commit.to_string())],
            &files.iter().cloned().collect(),
        )
    }

    /// With them, why they may lack one: a file that holds some is not as it was indexed. What the index stores of the
    /// others was concealed when it was written.
    fn values(&self) -> Result<&(Vec<String>, Option<Error>)> {
        if let Some(v) = self.values.get() {
            return Ok(v);
        }
        let files = self.store.files()?;
        let (mut all, mut lacking) = (Vec::new(), None);
        for f in files.iter().filter(|f| f.secrets) {
            match self.of(&f.path) {
                // a file that is gone is as little the one that was indexed as a changed one
                Ok(known) if known.is_empty() => {
                    lacking = lacking.or(Some(stale(&f.path, "cannot be read")));
                }
                Ok(known) => all.extend(known.iter().flat_map(|k| k.values.clone())),
                Err(e @ Error::Stale(_)) => lacking = lacking.or(Some(e)),
                Err(e) => return Err(e),
            }
        }
        // as they are now: what they held when the index was written is concealed in it
        for f in self.store.list_other_files()? {
            if f.secrets && !f.unread {
                all.extend(self.of(&f.path)?.iter().flat_map(|k| k.values.clone()));
            }
        }
        all.extend(self.ws.concealing.iter().flat_map(|c| c.values.clone()));
        Ok(self.values.get_or_init(|| (ordered(all), lacking)))
    }

    /// See digest.
    pub fn digest(&self) -> Result<String> {
        Ok(digest(self.ws, &self.values()?.0))
    }

    /// The values that are concealed in every text of this workspace.
    pub fn every_value(&self) -> Result<Vec<String>> {
        Ok(self.values()?.0.clone())
    }

    /// The workspace files a text names, alone or with a line or symbol after them.
    fn named(&self, s: &str, old: bool, out: &mut Files) {
        let mut take = |t: &str| {
            let t = t.split('#').next().unwrap_or_default();
            // "file:3", "file:3-9", "file:symbol": the file ends before a colon
            for end in t.match_indices(':').map(|(i, _)| i).chain([t.len()]) {
                let file = t[..end].trim_end_matches([',', '.']);
                if self.files.contains(file)
                    || self.known.borrow().contains_key(file)
                    || old && file.contains(['.', '/']) && !file.contains(char::is_whitespace)
                {
                    out.insert(file.to_string());
                }
            }
        };
        take(s);
        for t in s.split_whitespace() {
            take(t);
            for part in t.split([
                '"', '\'', '`', '(', ')', '[', ']', '{', '}', '<', '>', ',', ';', '|', '=',
            ]) {
                if part.len() < t.len() && !part.is_empty() {
                    take(part);
                }
            }
        }
    }

    /// Whether a value is also a name of the workspace, which is never changed where only the name may be meant.
    pub fn is_name(&self, value: &str) -> Result<bool> {
        Ok(self.names.contains(value)
            || self.files.iter().any(|f| f.contains(value))
            || self.store.symbols_named(value, "", 1)?.1 > 0)
    }

    /// s without the secrets of these files, those of the index and those recognized in s itself.
    pub fn text(&self, s: &str, files: &Files) -> Result<String> {
        match &self.values()?.1 {
            Some(e) => Err(e.clone()),
            None => self.without(s, files),
        }
    }

    fn without(&self, s: &str, files: &Files) -> Result<String> {
        let known = files.iter().map(|f| self.of(f));
        let known = known.collect::<Result<Vec<_>>>()?;
        let mut distinct: Vec<String> = Vec::new();
        let mut parts = Vec::new();
        for secret in known.iter().flat_map(|f| f.iter()).flat_map(|k| &k.secrets) {
            // all in s as it is: beside a value that was replaced another is not recognized
            let found = secret.in_context(s).into_iter();
            parts.extend(found.map(|at| (at, secret.shown.as_str())));
            if secret.distinct {
                distinct.push(secret.value.clone());
            }
        }
        let mut out = replaced(s, parts);
        for value in distinct.iter().chain(&self.values()?.0) {
            let head = value
                .char_indices()
                .nth(REMNANT)
                .map_or(value.len(), |x| x.0);
            if !out.contains(&value[..head]) {
                continue;
            }
            let next = anywhere(out.clone(), value);
            if next != out && !self.is_name(value)? {
                out = next;
            }
        }
        if !holds_secret(&out) {
            return Ok(out);
        }
        // a path or symbol written like a value stays
        let mut names = Vec::new();
        for s in scanned(&out, "text", &self.eye.allow) {
            let value = &out[s.at];
            if self.is_name(value)? {
                names.push(value.to_string());
            }
        }
        Ok(redact_but(&out, &self.eye.allow, &names))
    }

    /// The secrets of the files a message names, concealed in it.
    pub fn message(&self, s: &str) -> Result<String> {
        let mut files = Files::new();
        self.named(s, false, &mut files);
        self.text(s, &files)
    }

    /// What a model may get of a text of several lines: without the secrets of the files it names, and without any value
    /// the scanner recognizes, which allow lets through in an answer only. Files changed since the index stop it only
    /// where a word of the text may be a value of theirs: an item about other files is still sent.
    pub fn sent(&self, s: &str) -> Result<String> {
        let mut files = Files::new();
        self.named(s, false, &mut files);
        let lines: Vec<String> = s
            .split('\n')
            .map(|l| self.without(l, &files))
            .collect::<Result<_>>()?;
        let out = redact_secrets(&lines.join("\n"), &[]);
        if let Some(e) = &self.values()?.1 {
            let ends = |c: char| c.is_whitespace() || "\"'`()[]{}<>,;:=?&".contains(c);
            for w in out.split(ends).filter(|w| distinct(w)) {
                if !self.is_name(w)? {
                    return Err(e.clone());
                }
            }
        }
        Ok(out)
    }

    /// The lines of a file's text without its secrets, also where a value stands again and is not recognized there.
    pub fn source(&self, file: &str, text: &str) -> Result<Vec<String>> {
        let mut known = self.eye.know(file, text)?;
        lines_of(file, text)
            .into_iter()
            .enumerate()
            .map(|(i, l)| {
                let l = known.lines.remove(&(i + 1)).map_or(l, |(_, shown)| shown);
                self.text(&l, &Files::new())
            })
            .collect()
    }

    /// A text shown beside the place it was read from.
    pub fn beside(&self, place: &str, s: &str) -> Result<String> {
        let mut files = Files::new();
        self.named(place, false, &mut files);
        self.named(s, false, &mut files);
        self.text(s, &files)
    }

    /// The text itself where it names files, else what its place names, else what the answer names.
    fn scope(&self, s: &str, place: &Files, all: &Files) -> Files {
        let mut own = place.clone();
        self.named(s, false, &mut own);
        own.retain(|f| all.contains(f));
        if own.is_empty() { all.clone() } else { own }
    }

    pub fn value(&self, v: &Value, place: &Files, all: &Files) -> Result<Value> {
        Ok(match v {
            Value::String(s) => Value::String(self.text(s, &self.scope(s, place, all))?),
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|v| self.value(v, place, all))
                    .collect::<Result<_>>()?,
            ),
            Value::Object(o) => {
                let mut own = Files::new();
                for k in ["file", "target", "id"] {
                    if let Some(s) = o.get(k).and_then(Value::as_str) {
                        self.named(s, false, &mut own);
                    }
                }
                let place = if own.is_empty() { place } else { &own };
                Value::Object(
                    o.iter()
                        .map(|(k, v)| Ok((k, self.value(v, place, all)?)))
                        .collect::<Result<Object>>()?,
                )
            }
            other => other.clone(),
        })
    }

    /// Data without the secrets of the files it names.
    pub fn data(&self, v: &Value) -> Result<Value> {
        let (mut texts, mut all) = (Vec::new(), Files::new());
        strings(v, &mut texts);
        for t in texts {
            self.named(t, false, &mut all);
        }
        self.value(v, &Files::new(), &all)
    }

    /// Results of a check phase for a file.
    pub fn stored(&self, file: &str, results: &Value) -> Result<Value> {
        let place = Files::from([file.to_string()]);
        let mut texts = Vec::new();
        strings(results, &mut texts);
        let mut all = place.clone();
        for t in texts {
            self.named(t, false, &mut all);
        }
        self.value(results, &place, &all)
    }

    /// A finding as it is stored and answered: without the secrets of its file and of those it names.
    pub fn finding(&self, f: &mut FindingFact) -> Result<()> {
        let place = Files::from([f.location.file.clone()]);
        let mut texts = vec![f.message.as_str()];
        strings(&f.evidence, &mut texts);
        let mut all = place.clone();
        for t in texts {
            self.named(t, false, &mut all);
        }
        f.message = self.text(&f.message, &self.scope(&f.message, &place, &all))?;
        f.evidence = self.value(&f.evidence, &place, &all)?;
        Ok(())
    }

    fn section(&self, s: &mut Section, all: &Files) -> Result<()> {
        let mut place = Files::new();
        self.named(&s.title, false, &mut place);
        place.extend(s.citations.iter().map(|c| c.file.clone()));
        let mut done: HashSet<usize> = HashSet::new();
        for c in &mut s.citations {
            let (Basis::Indexed { source_hash, .. } | Basis::Read { source_hash }) = &c.basis;
            let known = self.of(&c.file)?;
            // a line is concealed by its number: it must be a line of the text that was read
            for (n, line) in (c.start..).zip(&mut c.lines) {
                let Some((text, shown)) = known.iter().find_map(|k| k.lines.get(&n)) else {
                    continue;
                };
                if text != line {
                    return Err(stale(
                        &c.file,
                        &format!("changed since it was read ({})", &source_hash[..8]),
                    ));
                }
                let numbered = format!("{n}| {line}");
                for (i, l) in s.lines.iter_mut().enumerate() {
                    if l.trim_start() == numbered && !done.contains(&i) {
                        let indent = l.len() - numbered.len();
                        *l = format!("{}{n}| {shown}", &l[..indent]);
                        done.insert(i);
                    }
                }
                *line = shown.clone();
            }
            for line in &mut c.lines {
                *line = self.text(line, &Files::new())?;
            }
        }
        s.title = self.text(&s.title, &self.scope(&s.title, &place, all))?;
        for l in &mut s.lines {
            *l = self.text(l, &self.scope(l, &place, all))?;
        }
        if let Some(claim) = &mut s.claim {
            for r in &mut claim.reasons {
                *r = self.text(r, &self.scope(r, &place, all))?;
            }
        }
        Ok(())
    }

    /// Whether a debug print holds what is shown of a known secret: a text of the index was concealed when it was stored.
    fn shows_a_redaction(&self, printed: &str) -> bool {
        printed.contains("...[")
            && self.known.borrow().values().any(|all| {
                all.iter().flat_map(|k| &k.secrets).any(|s| {
                    let shown = format!("{:?}", s.shown);
                    s.shown.ends_with(" chars]") && printed.contains(&shown[1..shown.len() - 1])
                })
            })
    }

    pub fn packet(&self, mut p: Packet) -> Result<Packet> {
        let mut texts: Vec<&str> = vec![&p.title];
        for s in &p.sections {
            texts.push(&s.title);
            texts.extend(s.lines.iter().map(String::as_str));
            texts.extend(s.citations.iter().map(|c| c.file.as_str()));
        }
        texts.extend(p.caveats.iter().map(String::as_str));
        strings(&p.data, &mut texts);
        let revisions: Vec<Revision> = ["base", "head"]
            .iter()
            .filter_map(|k| p.data.as_object()?.get(k)?.as_str())
            .filter_map(|r| {
                if r == revision_label(&Revision::Staged) {
                    Some(Revision::Staged)
                } else {
                    skim_core::re!(r"^[0-9a-f]{40,64}$")
                        .test(r)
                        .then(|| Revision::Commit(r.to_string()))
                }
            })
            .collect();
        let mut all = Files::new();
        for t in &texts {
            self.named(t, !revisions.is_empty(), &mut all);
        }
        all.extend(
            p.sections
                .iter()
                .flat_map(|s| s.citations.iter().map(|c| c.file.clone())),
        );
        self.learn(&revisions, &all)?;
        let before = format!("{p:?}");
        let none = Files::new();
        p.title = self.text(&p.title, &self.scope(&p.title, &none, &all))?;
        for s in &mut p.sections {
            self.section(s, &all)?;
        }
        for c in &mut p.caveats {
            *c = self.text(c, &self.scope(c, &none, &all))?;
        }
        for n in &mut p.next {
            if let Value::Object(o) = self.value(&Value::Object(n.args.clone()), &none, &all)? {
                n.args = o;
            }
        }
        p.data = self.value(&p.data, &none, &all)?;
        let after = format!("{p:?}");
        p.caveats
            .extend(unread(self.ws, &self.store.list_other_files()?));
        if after != before || self.shows_a_redaction(&after) {
            // check says so itself
            if !p.caveats.iter().any(|c| CAVEAT.ends_with(c.as_str())) {
                p.caveats.push(CAVEAT.into());
            }
        }
        Ok(p)
    }
}

fn strings<'v>(v: &'v Value, out: &mut Vec<&'v str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
        Value::Object(o) => o.iter().for_each(|(_, v)| strings(v, out)),
        _ => {}
    }
}

/// The answer without the value of any hard-coded secret.
pub fn conceal(session: &Session, packet: Packet) -> Result<Packet> {
    Concealer::new(session)?.packet(packet)
}

/// The error without the value of any hard-coded secret: an ambiguous target lists signatures.
pub fn conceal_error(session: &Session, e: Error) -> Error {
    let hide = |s: String| {
        Concealer::new(session)
            .and_then(|c| c.message(&s))
            .unwrap_or_else(|e| e.to_string())
    };
    match e {
        Error::Usage(s) => Error::Usage(hide(s)),
        Error::Target(s) => Error::Target(hide(s)),
        Error::Stale(s) => Error::Stale(s),
        Error::Other(s) => Error::Other(hide(s)),
    }
}

#[cfg(test)]
#[path = "conceal_tests.rs"]
mod tests;
