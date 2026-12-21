//! skim radar change: design-review candidates in one change between two revisions, from what the change analysis
//! already holds: the diff with its line text, the base and head indexes, the blast radius and the renames. Eight checks
//! look for the shape of a change that patches around a design instead of fixing it: call sites patched around an
//! unchanged owner, compatibility paths, a schema version bumped without a schema change, old and new paths side by
//! side, a layer over unchanged code, machinery for a guarantee the project has not chosen, an abstraction with one
//! implementation and errors swallowed by the change's own lines. Each candidate states the static facts it rests on,
//! the lines of the change, the project context (the stage .skim-rules.yaml declares, the blast radius of its target) and
//! why it is uncertain. Candidates are hypotheses for a review, never findings: no gate or exit code uses them, a
//! candidate the repository marks expected is listed apart, and what the facts cannot show is listed as an omission.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::blast::blast::SymbolChange;
use crate::blast::git::FileDiff;
use crate::config::{CHANGE_CHECKS, ChangeRadar, GUARANTEES};
use crate::error::Result;
use crate::review::change::Change;
use crate::slice::target::display_target;
use crate::store::Store;
use skim_core::jsre::JsRegex;
use skim_core::model::{MODULE_NAME, SymbolFact};
use skim_core::output::packet::Support;

/// Candidates kept per check; the rest are counted as an omission.
pub const MAX_PER_CHECK: usize = 50;
/// Characters of a source line an evidence line keeps.
const MAX_TEXT: usize = 160;
/// Lines before (and after) a call within which an added condition patches it.
const GUARD_BEFORE: i64 = 5;
const GUARD_AFTER: i64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Check {
    ChangeShape,
    UnneededCompatShim,
    GratuitousSchemaVersionBump,
    HalfMigratedIntermediateState,
    AccommodationLayerWorkaround,
    UnchosenGuaranteeBloat,
    OverAbstractionCeremony,
    SilentFallbackOrSwallowedError,
}

/// What System-1 is asked about a candidate, when the invocation consents: P(real) is the probability that the
/// candidate is a real design problem of the change (for a choice, the probability of its first option).
pub enum Ask {
    Predicate(&'static str),
    Choice(&'static str, &'static [&'static str]),
}

impl Check {
    pub const ALL: [Check; 8] = [
        Check::ChangeShape,
        Check::UnneededCompatShim,
        Check::GratuitousSchemaVersionBump,
        Check::HalfMigratedIntermediateState,
        Check::AccommodationLayerWorkaround,
        Check::UnchosenGuaranteeBloat,
        Check::OverAbstractionCeremony,
        Check::SilentFallbackOrSwallowedError,
    ];

    pub fn name(self) -> &'static str {
        CHANGE_CHECKS[self as usize]
    }

    pub fn ask(self) -> Ask {
        match self {
            Check::ChangeShape => Ask::Predicate(
                "Do these call sites patch around a problem of the unchanged symbol they call, a problem that belongs in that symbol (its owner), rather than handle a real difference between the callers? Judge only from the evidence.",
            ),
            Check::UnneededCompatShim => Ask::Predicate(
                "Is this compatibility path unneeded: does nothing that must keep working depend on the old name or location, given the project context? Judge only from the evidence.",
            ),
            Check::GratuitousSchemaVersionBump => Ask::Predicate(
                "Is this version bump gratuitous: does the change leave the stored or exchanged format the version describes unchanged? Judge only from the evidence.",
            ),
            Check::HalfMigratedIntermediateState => Ask::Predicate(
                "Does this change leave a half-done migration: an old and a new path both kept where one should replace the other? Judge only from the evidence.",
            ),
            Check::AccommodationLayerWorkaround => Ask::Predicate(
                "Does this new layer work around a flaw of the unchanged code it wraps, a flaw that should be fixed in that code instead? Judge only from the evidence.",
            ),
            Check::UnchosenGuaranteeBloat => Ask::Predicate(
                "Does this change build machinery for a guarantee the project has not chosen and the evidence does not require? Judge only from the evidence.",
            ),
            Check::OverAbstractionCeremony => Ask::Choice(
                "Is this abstraction justified by an existing variation in behavior or deployment? Judge only from its implementations, call sites and consumers in the evidence.",
                &[
                    "unnecessary",
                    "justified_by_existing_variation",
                    "justified_as_test_seam",
                ],
            ),
            Check::SilentFallbackOrSwallowedError => Ask::Predicate(
                "Does this code hide a failure, swallowing an error or falling back silently where its callers need to know? Judge only from the evidence.",
            ),
        }
    }
}

/// One claim about the change.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeCandidate {
    pub check: Check,
    /// What the claim is about: a symbol (file:name), a file or a line.
    pub target: String,
    /// The symbol id of the target, when it is a symbol.
    pub member: Option<String>,
    pub subject: String,
    /// The static measurements the claim rests on, e.g. ("implementations", 1).
    pub facts: Vec<(&'static str, usize)>,
    /// Lines it rests on: "file:line text" in the head revision, "was file:line text" in the base.
    pub evidence: Vec<String>,
    /// What the project says and what the target's blast radius is.
    pub context: Vec<String>,
    /// Why the claim is uncertain.
    pub uncertainty: Vec<String>,
    /// The note of the expected exception it matches.
    pub expected: Option<String>,
}

impl ChangeCandidate {
    /// The measured facts of the change hold; with uncertainty what they mean is open (partial). A System-1 verdict
    /// never changes it.
    pub fn status(&self) -> Support {
        if self.uncertainty.is_empty() {
            Support::Supported
        } else {
            Support::Partial
        }
    }
}

pub struct Inputs<'a> {
    pub change: &'a Change,
    /// The head index: the change's own, or the live one for the working tree.
    pub head: &'a Store,
    /// Files renamed between base and head, as (old, new) logical paths.
    pub renames: &'a [(String, String)],
    pub settings: &'a ChangeRadar,
    pub is_test: &'a dyn Fn(&str) -> bool,
    pub scope: &'a dyn Fn(&str) -> bool,
}

#[derive(Debug, Default)]
pub struct ChangeReport {
    pub candidates: Vec<ChangeCandidate>,
    /// What was not analyzed, and why.
    pub omissions: Vec<String>,
}

fn file_of(id: &str) -> &str {
    &id[..id.find('#').unwrap_or(id.len())]
}

/// The class or trait a method id belongs to.
fn owner_of(id: &str) -> Option<String> {
    let (file, q) = id.split_once('#')?;
    let (owner, _) = q.rsplit_once('.')?;
    Some(format!("{file}#{owner}"))
}

fn project_symbol(id: &str) -> bool {
    id.contains('#') && !id.starts_with("ext:") && !id.starts_with("unresolved:")
}

fn clip(text: &str) -> String {
    let t = skim_core::js::trim(text);
    if skim_core::js::utf16_len(t) <= MAX_TEXT {
        t.to_string()
    } else {
        format!("{}...", skim_core::js::slice_utf16(t, 0, MAX_TEXT))
    }
}

fn at(file: &str, line: i64, text: &str) -> String {
    format!("{file}:{line} {}", clip(text))
}

fn was(file: &str, line: i64, text: &str) -> String {
    format!("was {file}:{line} {}", clip(text))
}

/// A declaration as an evidence line: where it starts, its name and its indexed signature.
fn decl(s: &SymbolFact) -> String {
    at(
        &s.file,
        s.range.start_line,
        &format!("{}: {}", s.name, s.signature),
    )
}

/// The words of an identifier: camelCase, PascalCase and snake_case split, lower case.
fn words(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let boundary = c.is_uppercase()
            && i > 0
            && (chars[i - 1].is_lowercase()
                || chars.get(i + 1).is_some_and(|n| n.is_lowercase())
                    && chars[i - 1].is_uppercase());
        if boundary && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A declaration that only describes what implementations provide: a TS interface, or a type declared as a trait,
/// interface, protocol, abstract class or ABC.
fn is_abstraction(s: &SymbolFact) -> bool {
    s.kind == "interface"
        || (s.kind == "class"
            && skim_core::re!(r"\b(trait|interface|protocol|abstract)\b|\((ABC|Protocol)\b")
                .test(&s.signature))
}

struct Cx<'a> {
    i: &'a Inputs<'a>,
    base: &'a Store,
    head: &'a Store,
    /// Diffs of indexed, in-scope files outside tests, by their head path.
    by_head: HashMap<String, &'a FileDiff>,
    files: Vec<&'a FileDiff>,
    added: Vec<SymbolFact>,
    /// (base, head) pairs whose body or signature changed.
    modified: Vec<(SymbolFact, SymbolFact)>,
    removed: Vec<SymbolFact>,
    /// Ids of head symbols new or changed in the change.
    touched: HashSet<String>,
    /// Every path of the change, indexed or not.
    paths: Vec<String>,
    blast: HashMap<String, &'a SymbolChange>,
    out: Vec<ChangeCandidate>,
}

impl<'a> Cx<'a> {
    fn new(i: &'a Inputs<'a>, omissions: &mut Vec<String>) -> Result<Cx<'a>> {
        let change = i.change;
        let base = &change.base_store;
        let renamed: HashMap<&str, &str> = i
            .renames
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let normalized = |id: &str| -> String {
            match id.split_once('#') {
                Some((f, q)) => match renamed.get(f) {
                    Some(n) => format!("{n}#{q}"),
                    None => id.to_string(),
                },
                None => id.to_string(),
            }
        };
        let mut base_syms: BTreeMap<String, SymbolFact> = BTreeMap::new();
        let mut head_syms: Vec<SymbolFact> = Vec::new();
        let mut files: Vec<&FileDiff> = Vec::new();
        let mut paths = Vec::new();
        let (mut unindexed, mut tests) = (0, 0);
        for d in &change.diffs {
            let path = d.new_path.as_ref().or(d.old_path.as_ref()).expect("a path");
            paths.push(path.clone());
            if !(i.scope)(path) {
                continue;
            }
            let indexed = match &d.old_path {
                Some(p) if base.get_file(p)?.is_some() => true,
                _ => match &d.new_path {
                    Some(p) => i.head.get_file(p)?.is_some(),
                    None => false,
                },
            };
            if !indexed {
                unindexed += 1;
                continue;
            }
            if (i.is_test)(path) {
                tests += 1;
                continue;
            }
            files.push(d);
            if let Some(p) = &d.old_path {
                for s in base.list_symbols(Some(p))? {
                    base_syms.insert(normalized(&s.id), s);
                }
            }
            if let Some(p) = &d.new_path {
                head_syms.extend(i.head.list_symbols(Some(p))?);
            }
        }
        if unindexed > 0 {
            omissions.push(format!(
                "{unindexed} changed file(s) are not indexed (no language facts): only their paths are seen"
            ));
        }
        if tests > 0 {
            omissions.push(format!(
                "{tests} changed test file(s) are not judged; tests still count as implementations"
            ));
        }
        let head_ids: HashSet<&str> = head_syms.iter().map(|s| s.id.as_str()).collect();
        let mut added = Vec::new();
        let mut modified = Vec::new();
        for h in &head_syms {
            if h.name == MODULE_NAME {
                continue;
            }
            match base_syms.get(&h.id) {
                None => added.push(h.clone()),
                Some(b) if b.body_hash != h.body_hash || b.signature != h.signature => {
                    modified.push((b.clone(), h.clone()))
                }
                Some(_) => {}
            }
        }
        let removed: Vec<SymbolFact> = base_syms
            .iter()
            .filter(|(id, b)| b.name != MODULE_NAME && !head_ids.contains(id.as_str()))
            .map(|(_, b)| b.clone())
            .collect();
        let touched = added
            .iter()
            .map(|s| s.id.clone())
            .chain(modified.iter().map(|(_, h)| h.id.clone()))
            .collect();
        Ok(Cx {
            i,
            base,
            head: i.head,
            by_head: files
                .iter()
                .filter_map(|d| d.new_path.clone().map(|p| (p, *d)))
                .collect(),
            files,
            added,
            modified,
            removed,
            touched,
            paths,
            blast: change
                .report
                .symbols
                .iter()
                .map(|s| (s.target.clone(), s))
                .collect(),
            out: Vec::new(),
        })
    }

    fn stage(&self) -> Option<&str> {
        self.i.settings.stage.as_deref()
    }

    /// What the project and the blast radius say about a target.
    fn context(&self, member: Option<&str>) -> Vec<String> {
        let mut c = Vec::new();
        if let Some(s) = self.stage() {
            c.push(format!(
                "project stage: {s} (.skim-rules.yaml radar.change.stage)"
            ));
        }
        if let Some(sc) = member.and_then(|m| self.blast.get(&display_target(m))) {
            c.push(format!(
                "blast: {} {}, {} dependent(s) in other files, reached by {} entry point(s), {} test file(s)",
                if sc.exported { "exported" } else { "internal" },
                sc.kind,
                sc.external_dependents.len(),
                sc.entry_points.len(),
                sc.tests.len()
            ));
        }
        c
    }

    /// Why a claim that depends on who consumes the old path is uncertain under the declared stage.
    fn consumers_unknown(&self) -> Option<String> {
        match self.stage() {
            Some("prelaunch") => None,
            Some(_) => Some(
                "the project is published: released consumers may depend on the old path".into(),
            ),
            None => Some(
                "the project does not say whether released consumers exist (radar.change.stage)"
                    .into(),
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        check: Check,
        member: Option<&str>,
        target: String,
        subject: String,
        facts: Vec<(&'static str, usize)>,
        evidence: Vec<String>,
        uncertainty: Vec<String>,
    ) {
        let context = self.context(member);
        self.out.push(ChangeCandidate {
            check,
            target,
            member: member.map(str::to_string),
            subject,
            facts,
            evidence,
            context,
            uncertainty,
            expected: None,
        });
    }

    fn added_lines(&self, file: &str) -> &'a [(i64, String)] {
        self.by_head
            .get(file)
            .copied()
            .map_or(&[], |d| d.added.as_slice())
    }

    /// The innermost head symbol at a line: (target, symbol id) or the line itself at module level.
    fn enclosing(&self, file: &str, line: i64) -> Result<(String, Option<String>)> {
        Ok(match self.head.symbol_at(file, line, line)? {
            Some(s) if s.name != MODULE_NAME => (display_target(&s.id), Some(s.id)),
            _ => (format!("{file}:{line}"), None),
        })
    }

    /// Unchanged by the change: not new, and its body and signature as in the base.
    fn unchanged(&self, id: &str) -> bool {
        project_symbol(id) && !self.touched.contains(id)
    }
}

/// Candidates of one change, by check, then target and subject.
pub fn change_radar(i: &Inputs) -> Result<ChangeReport> {
    let mut omissions = Vec::new();
    let mut cx = Cx::new(i, &mut omissions)?;
    change_shape(&mut cx)?;
    compat_shims(&mut cx)?;
    schema_bumps(&mut cx)?;
    half_migrations(&mut cx)?;
    accommodation_layers(&mut cx)?;
    unchosen_guarantees(&mut cx)?;
    over_abstraction(&mut cx)?;
    silent_fallbacks(&mut cx)?;
    let expected: Vec<(JsRegex, &crate::config::ChangeExpected)> = i
        .settings
        .expected
        .iter()
        .map(|x| (JsRegex::new(&x.target, "").expect("validated regex"), x))
        .collect();
    let mut candidates = cx.out;
    for c in candidates.iter_mut() {
        if let Some((_, x)) = expected
            .iter()
            .find(|(t, x)| x.check == c.check.name() && t.test(&c.target))
        {
            c.expected = Some(x.note.clone());
        }
    }
    candidates.sort_by(|a, b| {
        a.check
            .cmp(&b.check)
            .then_with(|| a.expected.is_some().cmp(&b.expected.is_some()))
            .then_with(|| skim_core::js::cmp_utf16(&a.target, &b.target))
            .then_with(|| skim_core::js::cmp_utf16(&a.subject, &b.subject))
    });
    let mut kept: Vec<ChangeCandidate> = Vec::new();
    for check in Check::ALL {
        let all: Vec<ChangeCandidate> = candidates
            .iter()
            .filter(|c| c.check == check)
            .cloned()
            .collect();
        if all.len() > MAX_PER_CHECK {
            omissions.push(format!(
                "{}: {} candidate(s), only the first {MAX_PER_CHECK} are listed",
                check.name(),
                all.len()
            ));
        }
        kept.extend(all.into_iter().take(MAX_PER_CHECK));
    }
    Ok(ChangeReport {
        candidates: kept,
        omissions,
    })
}

/// change_shape: two or more changed callers of one unchanged symbol each gain a condition around their call to it,
/// while the symbol itself is not changed.
fn change_shape(cx: &mut Cx) -> Result<()> {
    let guard = skim_core::re!(
        r"\b(if|elif|unless|guard|when|match|switch|case|try|catch|except|rescue)\b|\?\?|\?\.|\bunwrap_or|\bor_else\b"
    );
    let mut by_callee: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (b, h) in &cx.modified {
        let before: HashSet<String> = cx
            .base
            .edges_from(&b.id, Some(&["calls"]))?
            .into_iter()
            .map(|e| e.to_id)
            .collect();
        let added: Vec<&(i64, String)> = cx
            .added_lines(&h.file)
            .iter()
            .filter(|(l, t)| *l >= h.range.start_line && *l <= h.range.end_line && guard.test(t))
            .collect();
        if added.is_empty() {
            continue;
        }
        let mut seen = HashSet::new();
        for e in cx.head.edges_from(&h.id, Some(&["calls"]))? {
            let t = e.to_id;
            if !cx.unchanged(&t) || !before.contains(&t) || !seen.insert(t.clone()) {
                continue;
            }
            let call = e.provenance.start_line;
            if let Some((l, text)) = added
                .iter()
                .find(|(l, _)| *l >= call - GUARD_BEFORE && *l <= call + GUARD_AFTER)
            {
                by_callee
                    .entry(t)
                    .or_default()
                    .push((h.id.clone(), at(&h.file, *l, text)));
            }
        }
    }
    for (t, patched) in by_callee {
        if patched.len() < 2 {
            continue;
        }
        let callers = cx.head.edges_to(&t, Some(&["calls"]))?;
        let all: BTreeSet<&str> = callers.iter().map(|e| e.from_id.as_str()).collect();
        let target = display_target(&t);
        cx.push(
            Check::ChangeShape,
            Some(&t),
            target.clone(),
            format!(
                "{} callers of unchanged {target} gain a condition around their call; {target} itself is not changed",
                patched.len()
            ),
            vec![("patched call sites", patched.len()), ("callers", all.len())],
            patched.into_iter().map(|(_, l)| l).collect(),
            vec!["the conditions may handle what differs between the callers rather than a flaw of the callee".into()],
        );
    }
    Ok(())
}

/// unneeded_compat_shim: a symbol moved out of a file that stays behind to re-export it, or a new deprecation marker.
fn compat_shims(cx: &mut Cx) -> Result<()> {
    let removed = cx.removed.clone();
    for r in removed.iter().filter(|r| r.exported) {
        let old = r.file.as_str();
        if cx.head.get_file(old)?.is_none() {
            continue;
        }
        let module = format!("{old}#{MODULE_NAME}");
        let (named, _) = cx.head.symbols_named(&r.name, "", 20)?;
        for m in named.iter().filter(|m| m.file != old && m.name == r.name) {
            let reexported = cx
                .head
                .refs_to(&m.id)?
                .iter()
                .any(|x| x.from_id == module && x.kind == "import");
            if !reexported {
                continue;
            }
            let through: BTreeSet<String> = cx
                .head
                .edges_to(&module, Some(&["imports"]))?
                .into_iter()
                .map(|e| file_of(&e.from_id).to_string())
                .filter(|f| f != old)
                .collect();
            let mut evidence: Vec<String> = cx
                .added_lines(old)
                .iter()
                .filter(|(_, t)| t.contains(&r.name))
                .take(2)
                .map(|(l, t)| at(old, *l, t))
                .collect();
            let line = cx
                .files
                .iter()
                .find(|d| d.old_path.as_deref() == Some(old))
                .and_then(|d| d.removed.iter().find(|(n, _)| *n == r.range.start_line));
            evidence.push(match line {
                Some((n, text)) => was(old, *n, text),
                None => format!("was {}", decl(r)),
            });
            let mut uncertainty: Vec<String> = cx.consumers_unknown().into_iter().collect();
            if !through.is_empty() {
                uncertainty.push(format!(
                    "{} file(s) of the project still import through it, so they were not migrated",
                    through.len()
                ));
            }
            cx.push(
                Check::UnneededCompatShim,
                Some(&m.id),
                old.to_string(),
                format!(
                    "{old} stays to re-export {} after it moved to {}",
                    r.name, m.file
                ),
                vec![("project files importing through it", through.len())],
                evidence,
                uncertainty,
            );
        }
    }
    let marker = skim_core::re!(
        r"@deprecated\b|#\[deprecated\b|\[Obsolete\b|@Deprecated\b|DeprecationWarning|\bdeprecated\("
    );
    let mut hits: Vec<(String, i64, String)> = Vec::new();
    for d in &cx.files {
        let Some(f) = &d.new_path else { continue };
        for (l, t) in d.added.iter().filter(|(_, t)| marker.test(t)) {
            hits.push((f.clone(), *l, t.clone()));
        }
    }
    for (f, l, t) in hits {
        // the marker annotates the declaration below it, or sits inside the symbol it marks
        let (target, member) = match cx.head.symbol_at(&f, l + 1, l + 1)? {
            Some(s) if s.name != MODULE_NAME && s.range.start_line >= l => {
                (display_target(&s.id), Some(s.id))
            }
            _ => cx.enclosing(&f, l)?,
        };
        let uncertainty = cx.consumers_unknown().into_iter().collect();
        cx.push(
            Check::UnneededCompatShim,
            member.as_deref(),
            target.clone(),
            format!("{target} is newly marked deprecated and kept"),
            vec![],
            vec![at(&f, l, &t)],
            uncertainty,
        );
    }
    Ok(())
}

/// gratuitous_schema_version_bump: a schema or format version constant raised while nothing of a schema changed: no
/// migration, SQL or schema file (where indexed tables come from), no DDL in any changed file.
fn schema_bumps(cx: &mut Cx) -> Result<()> {
    let version = skim_core::re!(
        r"\b([A-Za-z_]*?(?:schema|format|db|database|data|store|storage|index|protocol|wire|api|migration|model|cache|file)[A-Za-z_]*?_?version|user_version)\b[^=:\n]{0,40}?[=:]\s*(?:[\w<>]+\s*=\s*)?(\d+)",
        "i"
    );
    let ddl = skim_core::re!(
        r"\b(create|alter|drop)\s+(table|index|view|column)\b|\badd\s+column\b",
        "i"
    );
    let key = |t: &str| -> Option<(String, u64)> {
        let m = version.exec(t)?;
        Some((
            skim_core::js::to_lower(&m.get(1)?).replace('_', ""),
            m.get(2)?.parse().ok()?,
        ))
    };
    let mut bumps: Vec<(String, i64, String, u64, u64, i64, String)> = Vec::new();
    for d in &cx.files {
        let (Some(f), Some(_)) = (&d.new_path, &d.old_path) else {
            continue;
        };
        for (l, t) in &d.added {
            let Some((k, to)) = key(t) else { continue };
            if let Some((ol, ot, from)) = d.removed.iter().find_map(|(ol, ot)| {
                key(ot)
                    .filter(|(ok, _)| *ok == k)
                    .map(|(_, from)| (*ol, ot.clone(), from))
            }) && to > from
            {
                bumps.push((f.clone(), *l, t.clone(), from, to, ol, ot));
            }
        }
    }
    let schema_file = skim_core::re!(r"migrat|schema|\.(sql|proto|avsc|graphql|prisma)$", "i");
    for (f, l, t, from, to, ol, ot) in bumps {
        let other_files: Vec<&String> = cx
            .paths
            .iter()
            .filter(|p| **p != f && schema_file.test(p))
            .collect();
        let ddl_changed = cx.files.iter().any(|d| {
            let own = d.new_path.as_deref() == Some(f.as_str());
            d.added
                .iter()
                .chain(&d.removed)
                .any(|(n, x)| !(own && (*n == l || *n == ol)) && ddl.test(x))
        });
        if !other_files.is_empty() || ddl_changed {
            continue;
        }
        let (target, member) = cx.enclosing(&f, l)?;
        let mut uncertainty = vec![
            "a format the index does not see (serialized structs, files, wire messages) may have changed".to_string(),
        ];
        uncertainty.extend(cx.consumers_unknown());
        cx.push(
            Check::GratuitousSchemaVersionBump,
            member.as_deref(),
            target,
            format!("version raised from {from} to {to} with no table, migration, schema file or DDL changed"),
            vec![("from", from as usize), ("to", to as usize), ("schema changes found", 0)],
            vec![at(&f, l, &t), was(&f, ol, &ot)],
            uncertainty,
        );
    }
    Ok(())
}

/// half_migrated_intermediate_state: a new symbol named as the successor of one that stays (fooV2 beside foo).
fn half_migrations(cx: &mut Cx) -> Result<()> {
    let successor = skim_core::re!(r"^(.+?)(?:_?[Vv](\d+)|_?New|_new|_?Next|_next|2)$");
    let prefixed = skim_core::re!(r"^(?:new|New|next|Next)_?(.+)$");
    let added = cx.added.clone();
    for n in added.iter().filter(|s| {
        matches!(
            s.kind.as_str(),
            "function" | "method" | "class" | "interface" | "variable"
        )
    }) {
        let mut olds: Vec<String> = Vec::new();
        if let Some(m) = successor.exec(&n.name) {
            let stem = m.get(1).unwrap_or_default();
            olds.push(stem.clone());
            if let Some(v) = m
                .get(2)
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|v| *v > 1)
            {
                olds.push(format!("{stem}V{}", v - 1));
                olds.push(format!("{stem}_v{}", v - 1));
            }
        } else if let Some(m) = prefixed.exec(&n.name) {
            let stem = m.get(1).unwrap_or_default();
            let mut lower = stem.clone();
            if let Some(c) = stem.chars().next() {
                lower = format!("{}{}", c.to_lowercase(), &stem[c.len_utf8()..]);
            }
            olds.push(stem);
            olds.push(lower);
        }
        let new_callers = cx
            .head
            .edges_to(&n.id, Some(&["calls", "instantiates"]))?
            .len();
        for name in olds {
            if name.is_empty() || name == n.name {
                continue;
            }
            let (named, _) = cx.head.symbols_named(&name, "", 20)?;
            for o in named
                .iter()
                .filter(|o| o.name == name && o.kind == n.kind)
                .filter(|o| !(cx.i.is_test)(&o.file))
            {
                let callers: Vec<String> = cx
                    .head
                    .edges_to(&o.id, Some(&["calls", "instantiates"]))?
                    .into_iter()
                    .map(|e| e.from_id)
                    .filter(|f| *f != n.id)
                    .collect();
                let mut uncertainty = vec![
                    "the names suggest a successor; the two may serve different needs".to_string(),
                ];
                if callers.is_empty() {
                    uncertainty.push(
                        "the old path has no caller left: it may only be left to delete".into(),
                    );
                }
                uncertainty.extend(cx.consumers_unknown());
                let target = display_target(&n.id);
                cx.push(
                    Check::HalfMigratedIntermediateState,
                    Some(&n.id),
                    target.clone(),
                    format!(
                        "{target} is added beside {}, which stays: the old one has {} caller(s), the new one {new_callers}",
                        display_target(&o.id),
                        callers.len()
                    ),
                    vec![("old callers", callers.len()), ("new callers", new_callers)],
                    vec![decl(n), decl(o)],
                    uncertainty,
                );
            }
        }
    }
    Ok(())
}

/// accommodation_layer_workaround: changed callers stop calling an unchanged symbol and call a new one that wraps it.
fn accommodation_layers(cx: &mut Cx) -> Result<()> {
    let added: HashMap<String, SymbolFact> =
        cx.added.iter().map(|s| (s.id.clone(), s.clone())).collect();
    let mut layers: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (b, h) in &cx.modified {
        let before: HashSet<String> = cx
            .base
            .edges_from(&b.id, Some(&["calls"]))?
            .into_iter()
            .map(|e| e.to_id)
            .collect();
        let after: HashSet<String> = cx
            .head
            .edges_from(&h.id, Some(&["calls"]))?
            .into_iter()
            .map(|e| e.to_id)
            .collect();
        for w in after.iter().filter(|w| added.contains_key(*w)) {
            for e in cx.head.edges_from(w, Some(&["calls"]))? {
                let t = e.to_id;
                if cx.unchanged(&t) && before.contains(&t) && !after.contains(&t) {
                    layers.entry((w.clone(), t)).or_default().push(h.id.clone());
                }
            }
        }
    }
    for ((w, t), callers) in layers {
        let mut callers = callers;
        callers.sort();
        callers.dedup();
        let direct = cx
            .head
            .edges_to(&t, Some(&["calls"]))?
            .iter()
            .filter(|e| e.from_id != w)
            .count();
        let layer = &added[&w];
        let mut evidence = vec![decl(layer)];
        for c in &callers {
            if let Some(s) = cx.head.get_symbol(c)?
                && let Some((l, text)) = cx.added_lines(&s.file).iter().find(|(l, x)| {
                    *l >= s.range.start_line && *l <= s.range.end_line && x.contains(&layer.name)
                })
            {
                evidence.push(at(&s.file, *l, text));
            }
        }
        let (wt, tt) = (display_target(&w), display_target(&t));
        cx.push(
            Check::AccommodationLayerWorkaround,
            Some(&w),
            wt.clone(),
            format!("{wt} is added over unchanged {tt}: {} caller(s) now call it instead", callers.len()),
            vec![("rerouted callers", callers.len()), ("direct callers left", direct)],
            evidence,
            vec!["a new layer may add a real responsibility (mapping, logging, policy) rather than hide a flaw of the code it wraps".into()],
        );
    }
    Ok(())
}

/// unchosen_guarantee_bloat: new symbols named for a guarantee (retry, cache, queue, ...) the project has not chosen.
fn unchosen_guarantees(cx: &mut Cx) -> Result<()> {
    let inputs = cx.i;
    let chosen = inputs.settings.guarantees.as_ref();
    let mut found: BTreeMap<&'static str, Vec<SymbolFact>> = BTreeMap::new();
    for s in &cx.added {
        let w = words(&s.name);
        for (g, vocabulary) in GUARANTEES {
            let hit = vocabulary.iter().any(|v| match v.split_once(' ') {
                Some((a, b)) => w.windows(2).any(|p| p[0] == a && p[1].starts_with(b)),
                None => w.iter().any(|x| x == v),
            });
            if hit {
                found.entry(g).or_default().push(s.clone());
            }
        }
    }
    for (g, symbols) in found {
        if chosen.is_some_and(|c| c.iter().any(|x| x == g)) {
            continue;
        }
        let lines: i64 = symbols
            .iter()
            .filter(|s| {
                !symbols
                    .iter()
                    .any(|o| o.id != s.id && s.id.starts_with(&format!("{}.", o.id)))
            })
            .map(|s| s.range.end_line - s.range.start_line + 1)
            .sum();
        let first = &symbols[0];
        let mut uncertainty =
            vec!["a guarantee is recognized by the names of the new symbols only".to_string()];
        if chosen.is_none() {
            uncertainty
                .push("the project declares no chosen guarantees (radar.change.guarantees)".into());
        }
        cx.push(
            Check::UnchosenGuaranteeBloat,
            Some(&first.id),
            display_target(&first.id),
            format!(
                "{g} machinery added ({} symbol(s), {lines} line(s)) while the project does not choose {g}",
                symbols.len()
            ),
            vec![("symbols", symbols.len()), ("lines", lines.max(0) as usize)],
            symbols
                .iter()
                .take(5)
                .map(decl)
                .collect(),
            uncertainty,
        );
    }
    Ok(())
}

/// over_abstraction_ceremony: a new abstraction with at most one implementation (a test double counts: two adapters
/// make a seam real), or a new factory with one product.
fn over_abstraction(cx: &mut Cx) -> Result<()> {
    let overrides = cx.head.list_edges(Some("overrides"))?;
    let added = cx.added.clone();
    for a in added.iter().filter(|s| is_abstraction(s)) {
        let prefix = format!("{}.", a.id);
        let members: Vec<SymbolFact> = cx
            .head
            .list_symbols(Some(&a.file))?
            .into_iter()
            .filter(|m| m.id.starts_with(&prefix))
            .collect();
        if members.is_empty() {
            continue;
        }
        let ids: HashSet<&str> = members.iter().map(|m| m.id.as_str()).collect();
        let owners: BTreeSet<String> = overrides
            .iter()
            .filter(|e| ids.contains(e.to_id.as_str()))
            .filter_map(|e| owner_of(&e.from_id))
            .collect();
        if owners.len() > 1 {
            continue;
        }
        let tests = owners.iter().filter(|o| (cx.i.is_test)(file_of(o))).count();
        let mut calls = 0;
        let mut consumers: BTreeSet<String> = BTreeSet::new();
        for m in &members {
            for e in cx.head.edges_to(&m.id, Some(&["calls"]))? {
                calls += 1;
                let f = file_of(&e.from_id);
                if f != a.file {
                    consumers.insert(f.to_string());
                }
            }
        }
        let mut evidence = vec![decl(a)];
        for o in &owners {
            if let Some(s) = cx.head.get_symbol(o)? {
                evidence.push(decl(&s));
            }
        }
        let mut uncertainty = vec![
            "implementations outside the index (plugins, generated or dynamically loaded code) are not seen".to_string(),
        ];
        if a.kind != "interface" {
            uncertainty.push("recognized as an abstraction by its declaration text".into());
        }
        let target = display_target(&a.id);
        cx.push(
            Check::OverAbstractionCeremony,
            Some(&a.id),
            target.clone(),
            format!(
                "{target} is a new abstraction with {} implementation(s), {calls} call site(s) and {} consumer file(s)",
                owners.len(),
                consumers.len()
            ),
            vec![
                ("implementations", owners.len() - tests),
                ("test implementations", tests),
                ("members", members.len()),
                ("call sites", calls),
                ("consumer files", consumers.len()),
            ],
            evidence,
            uncertainty,
        );
    }
    let factory = skim_core::re!(r"^(create|make|build)[A-Z_]|[Ff]actory");
    for f in added
        .iter()
        .filter(|s| matches!(s.kind.as_str(), "function" | "method") && factory.test(&s.name))
    {
        let products: BTreeSet<String> = cx
            .head
            .edges_from(&f.id, Some(&["calls", "instantiates"]))?
            .into_iter()
            .map(|e| e.to_id)
            .filter(|t| project_symbol(t))
            .collect();
        if products.len() != 1 {
            continue;
        }
        let product = products.into_iter().next().expect("one product");
        let callers = cx.head.edges_to(&f.id, Some(&["calls"]))?.len();
        let target = display_target(&f.id);
        cx.push(
            Check::OverAbstractionCeremony,
            Some(&f.id),
            target.clone(),
            format!(
                "{target} is a new factory with one product, {}",
                display_target(&product)
            ),
            vec![("products", 1), ("call sites", callers)],
            vec![decl(f)],
            vec!["a factory may hide construction a caller should not know".into()],
        );
    }
    Ok(())
}

/// silent_fallback_or_swallowed_error: lines the change adds that drop an error or fall back to a default.
fn silent_fallbacks(cx: &mut Cx) -> Result<()> {
    const ONE: &[(&str, &str)] = &[
        ("empty catch block", r"\bcatch\s*(\([^)]*\))?\s*\{\s*\}"),
        (
            "promise rejection dropped",
            r"\.catch\(\s*(\([^)]*\)|\w+)\s*=>\s*(\{\s*\}|null|undefined|false|0|\[\])\s*\)",
        ),
        (
            "exception passed over",
            r"^\s*except\b[^:]*:\s*(pass|\.\.\.)\s*$",
        ),
        ("error rescued to nil", r"\brescue\b[^#]*\bnil\s*$"),
        (
            "error discarded",
            r"\bErr\(\s*_\s*\)\s*=>\s*(\{\s*\}|\(\)|continue|None\b|Ok\()",
        ),
        ("result discarded", r"^\s*let\s+_\s*=\s*[^;]*\("),
        ("error turned into None", r"\.ok\(\)\s*;\s*$"),
        ("error assigned to _", r"^\s*_\s*(,\s*_\s*)?=\s*[\w.]+\("),
    ];
    let opener = skim_core::re!(
        r"\bcatch\b[^{]*\{\s*$|^\s*except\b[^:]*:\s*$|\bif\s+err\s*!=\s*nil\s*\{\s*$|^\s*rescue\b[^#]*$"
    );
    let fallback = skim_core::re!(
        r#"^\s*(pass|\.\.\.|\}|continue;?|return\s*(None|null|undefined|nil|false|0|""|''|\[\]|\{\}|nil,\s*nil)?\s*;?)\s*$"#
    );
    let patterns: Vec<(&str, JsRegex)> = ONE
        .iter()
        .map(|(n, p)| (*n, JsRegex::new(p, "").expect("valid pattern")))
        .collect();
    let mut hits: Vec<(String, i64, &'static str, Vec<String>)> = Vec::new();
    for d in &cx.files {
        let Some(f) = &d.new_path else { continue };
        let lines: HashMap<i64, &String> = d.added.iter().map(|(l, t)| (*l, t)).collect();
        for (l, t) in &d.added {
            if let Some((name, _)) = patterns.iter().find(|(_, re)| re.test(t)) {
                hits.push((f.clone(), *l, *name, vec![at(f, *l, t)]));
            } else if opener.test(t)
                && let Some(next) = lines.get(&(l + 1)).filter(|n| fallback.test(n.as_str()))
            {
                hits.push((
                    f.clone(),
                    *l,
                    "error handled by a silent default",
                    vec![at(f, *l, t), at(f, l + 1, next)],
                ));
            }
        }
    }
    for (f, l, name, evidence) in hits {
        let (target, member) = cx.enclosing(&f, l)?;
        cx.push(
            Check::SilentFallbackOrSwallowedError,
            member.as_deref(),
            target,
            format!("{name} at {f}:{l}"),
            vec![],
            evidence,
            vec!["the fallback may be the intended contract: check what the callers expect".into()],
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_split_into_words() {
        assert_eq!(words("retryWithBackoff"), ["retry", "with", "backoff"]);
        assert_eq!(words("HTTPRateLimiter"), ["http", "rate", "limiter"]);
        assert_eq!(words("dedupe_events"), ["dedupe", "events"]);
        assert_eq!(
            owner_of("src/a.go#Mem.Get").as_deref(),
            Some("src/a.go#Mem")
        );
        assert_eq!(Check::ALL.map(Check::name), CHANGE_CHECKS);
    }
}
