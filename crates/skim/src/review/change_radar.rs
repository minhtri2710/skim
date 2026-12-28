//! skim radar change: design-review candidates in one change between two revisions, from what the change analysis
//! already holds: the diff with its line text, the base and head indexes, the blast radius and the renames. Eight checks
//! look for the shape of a change that patches around a design instead of fixing it: guard lines added near calls of an
//! unchanged symbol, compatibility paths, a schema version bumped without a schema change, old and new paths side by
//! side, a layer over unchanged code, machinery for a guarantee the project has not chosen, an abstraction with one
//! implementation and errors swallowed by the change's own lines. Each candidate states the static facts it rests on,
//! the lines of the change, the project context (the stage .skim-rules.yaml declares, the blast radius of its target) and
//! why it is uncertain. Candidates are hypotheses for a review, never findings: no gate or exit code uses them, a
//! candidate the repository marks expected is listed apart, and what the facts cannot show is listed as an omission.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::blast::blast::SymbolChange;
use crate::blast::git::{FileDiff, Revision, revision_lines};
use crate::blast::pairs::{Notes, Pairs, Twin, file_of};
use crate::config::{CHANGE_CHECKS, ChangeRadar, GUARANTEES};
use crate::error::Result;
use crate::git::Hardened;
use crate::lang::syntax::NAME_CONFIDENCE;
use crate::lang::{is_typescript_family, language_of};
use crate::review::change::Change;
use crate::slice::target::display_target;
use crate::store::Store;
use skim_core::jsre::JsRegex;
use skim_core::model::{EdgeFact, MODULE_NAME, SymbolFact};
use skim_core::output::packet::Support;

/// Candidates kept per check; the rest are counted as an omission.
pub const MAX_PER_CHECK: usize = 50;
/// Characters of a source line an evidence line keeps.
const MAX_TEXT: usize = 160;
/// Lines before (and after) a call within which an added condition patches it.
const GUARD_BEFORE: i64 = 5;
const GUARD_AFTER: i64 = 3;
/// Edges that call a symbol.
const CALLS: &[&str] = &["calls", "instantiates"];
/// Time all searches of one report may take, and what one search may print.
const SEARCH_TIME: Duration = Duration::from_secs(60);
const SEARCH_BYTES: usize = 4 << 20;
/// Places of lines that name a symbol shown with their number.
const PLACES: usize = 3;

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

/// Whether an edge says what it calls. A call on a receiver of unknown type that only one method in sight has the name of
/// is stored too, as a guess (NAME_CONFIDENCE): it is no resolved call.
fn resolved(e: &EdgeFact) -> bool {
    e.provenance.confidence > NAME_CONFIDENCE
}

/// The kind of reference a real call of an edge's target leaves, for the two details of TS/JS edges that alone do not
/// show one (extract::calls): a call of a parameter or of a returned method is stored as one of the function around its
/// declaration, and a setter's declaration as a read of the getter.
fn witness(e: &EdgeFact) -> Option<&'static str> {
    match e.provenance.detail.as_str() {
        "enclosing symbol of local function" => Some("call"),
        "getter" => Some("read"),
        _ => None,
    }
}

/// The calls one symbol makes of another.
#[derive(Default)]
struct Calls {
    /// Lines of calls, and whether each is resolved (else matched by name only).
    lines: BTreeMap<i64, bool>,
    /// Resolved call sites: a lower bound.
    sites: usize,
}

impl Calls {
    fn known(&self) -> bool {
        self.lines.values().any(|k| *k)
    }
}

/// The calls that edges stand for, by caller and callee. An edge that needs a witness is a call only where the caller has
/// one, and is at its line; without it the edge is no call at all.
fn calls(store: &Store, edges: Vec<EdgeFact>) -> Result<BTreeMap<(String, String), Calls>> {
    let mut by_pair: BTreeMap<(String, String), Vec<EdgeFact>> = BTreeMap::new();
    for e in edges {
        by_pair
            .entry((e.from_id.clone(), e.to_id.clone()))
            .or_default()
            .push(e);
    }
    let mut out = BTreeMap::new();
    for ((from, to), edges) in by_pair {
        let mut c = Calls::default();
        let kinds: BTreeSet<&str> = edges.iter().filter_map(witness).collect();
        for e in edges.iter().filter(|e| witness(e).is_none()) {
            *c.lines.entry(e.provenance.start_line).or_default() |= resolved(e);
            c.sites += usize::from(resolved(e));
        }
        if !kinds.is_empty() {
            let mut seen = 0;
            for r in store.refs_from(&from)? {
                if r.to_id == to && kinds.contains(r.kind.as_str()) {
                    c.lines.insert(r.range.start_line, true);
                    seen += 1;
                }
            }
            c.sites = c.sites.max(edges.len().min(seen));
        }
        if !c.lines.is_empty() {
            out.insert((from, to), c);
        }
    }
    Ok(out)
}

/// The resolved callers of a symbol: a lower bound. Tests are apart everywhere.
#[derive(Default)]
struct Callers {
    production: BTreeSet<String>,
    tests: BTreeSet<String>,
    /// Calls in production and in tests.
    sites: usize,
    test_sites: usize,
}

/// Lines of the head revision that hold a name as a word: the shown path, the index path, the line and how many times.
#[derive(Default)]
struct Named {
    lines: Vec<(String, Option<String>, i64, usize)>,
    /// Why there may be more.
    partial: Option<String>,
}

/// Lines that name a symbol where the index ties no call or import to it: calls it could not resolve or only guessed,
/// uses as a value, comments, strings and other declarations of the name. Which are calls is unknown.
struct Loose {
    /// Production first.
    places: Vec<String>,
    /// How many of them are in tests.
    tests: usize,
    /// Imports of the symbol.
    imports: usize,
    /// The symbol calls itself.
    recursive: bool,
    partial: Option<String>,
}

impl Loose {
    /// Their number, when it is the whole number.
    fn fact(&self, name: &'static str) -> Option<(&'static str, usize)> {
        self.partial.is_none().then_some((name, self.places.len()))
    }

    fn text(&self, name: &str) -> Option<String> {
        let n = self.places.len();
        let mut shown = self.places[..n.min(PLACES)].join(", ");
        if n > PLACES {
            shown.push_str(", ...");
        }
        if self.tests > 0 {
            shown.push_str(&format!("; {} in tests", self.tests));
        }
        match (&self.partial, n) {
            (None, 0) => None,
            (None, _) => Some(format!(
                "{n} more line(s) name {name} without a resolved call or import of it ({shown}): whether they call it is unknown"
            )),
            (Some(why), 0) => Some(format!("whether other lines call {name} is unknown: {why}")),
            (Some(why), _) => Some(format!(
                "at least {n} more line(s) name {name} without a resolved call or import of it ({shown}): whether they call it is unknown, and {why}"
            )),
        }
    }
}

/// How many times text holds name as a whole identifier; $ is part of one where dollar says so.
fn times_named(text: &str, name: &str, dollar: bool) -> usize {
    let part = |c: char| c.is_alphanumeric() || c == '_' || dollar && c == '$';
    let (first, last) = (name.chars().next(), name.chars().next_back());
    text.match_indices(name)
        .filter(|(at, _)| {
            let before = text[..*at].chars().next_back();
            let after = text[at + name.len()..].chars().next();
            // a name may start or end with a mark no identifier goes on after (#field, ruby's empty?)
            !(first.is_some_and(part) && before.is_some_and(part))
                && !(last.is_some_and(part) && after.is_some_and(part))
        })
        .count()
}

/// Whether calls of a symbol spell its name: not those of a constructor or of a method the language calls for an
/// operator, nor of a name that is no word (callback@12, a setter's name=).
fn spelled(name: &str) -> bool {
    let word = name.strip_prefix('#').unwrap_or(name);
    let word = word.strip_suffix(['?', '!']).unwrap_or(word);
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        && !(word.starts_with("__") && word.ends_with("__"))
        && !matches!(word, "constructor" | "default" | "init" | "initialize")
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
    /// Base symbols not known to be where they were in any changed file, judged or not.
    gone: Vec<SymbolFact>,
    pairs: &'a Pairs,
    /// Ids of the symbols the change adds, changes or removes, and of those around them: a body hash leaves out the
    /// functions nested in a body.
    touched: HashSet<String>,
    /// Every changed file, by its head path.
    changed: HashSet<String>,
    /// Every path of the change, indexed or not.
    paths: Vec<String>,
    blast: HashMap<String, &'a SymbolChange>,
    named: RefCell<HashMap<(String, bool), Rc<Named>>>,
    /// Reads the text of files.
    git: std::cell::OnceCell<Option<Hardened>>,
    /// Time left for searches.
    search_time: std::cell::Cell<Duration>,
    out: Vec<ChangeCandidate>,
}

impl<'a> Cx<'a> {
    fn new(i: &'a Inputs<'a>, omissions: &mut Vec<String>) -> Result<Cx<'a>> {
        let change = i.change;
        let base = &change.base_store;
        let mut base_syms: Vec<SymbolFact> = Vec::new();
        let mut head_syms: Vec<SymbolFact> = Vec::new();
        let mut files: Vec<&FileDiff> = Vec::new();
        let mut paths = Vec::new();
        let (mut unindexed, mut tests) = (0, 0);
        // every changed file, judged or not: a rename is a removed and an added file here
        let (mut every_base, mut every_head) = (Vec::new(), Vec::new());
        let mut changed = HashSet::new();
        for d in &change.diffs {
            let path = d.new_path.as_ref().or(d.old_path.as_ref()).expect("a path");
            paths.push(path.clone());
            // a symbol changed in a test or outside the scope is not judged, and not unchanged either
            let base_all = match &d.old_path {
                Some(p) => base.list_symbols(Some(p))?,
                None => vec![],
            };
            let head_all = match &d.new_path {
                Some(p) => i.head.list_symbols(Some(p))?,
                None => vec![],
            };
            changed.extend(d.new_path.clone());
            every_base.extend(base_all.iter().cloned());
            every_head.extend(head_all.iter().cloned());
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
            base_syms.extend(base_all);
            head_syms.extend(head_all);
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
        let pairs = &change.pairs;
        let touched = pairs.changed(&every_base, &every_head);
        let unknown: Vec<&SymbolFact> = every_head
            .iter()
            .filter(|s| pairs.base_of.get(&s.id) == Some(&Twin::Unknown))
            .collect();
        if !unknown.is_empty() {
            let judged: HashSet<&str> = head_syms.iter().map(|s| s.id.as_str()).collect();
            let named: Vec<String> = unknown
                .iter()
                .filter(|s| judged.contains(s.id.as_str()))
                .map(|s| display_target(&s.id))
                .collect();
            let mut shown = named[..named.len().min(PLACES)].join(", ");
            if named.len() > PLACES {
                shown.push_str(", ...");
            }
            if named.len() < unknown.len() {
                let apart = if named.is_empty() { "" } else { "; " };
                shown.push_str(&format!(
                    "{apart}{} in files that are not judged",
                    unknown.len() - named.len()
                ));
            }
            omissions.push(format!(
                "{} symbol(s) of changed files could not be matched between base and head, as others share their name or they are callbacks ({shown}): nothing is claimed that needs to know whether they are new, changed or the same",
                unknown.len()
            ));
        }
        let mut added = Vec::new();
        let mut modified = Vec::new();
        let old: HashMap<&str, &SymbolFact> =
            every_base.iter().map(|s| (s.id.as_str(), s)).collect();
        for h in head_syms.iter().filter(|h| h.name != MODULE_NAME) {
            match &pairs.base_of[&h.id] {
                Twin::Absent => added.push(h.clone()),
                Twin::Is(b) => {
                    let b = old[b.as_str()];
                    if b.body_hash != h.body_hash || !b.same_signature(h) {
                        modified.push((b.clone(), h.clone()));
                    }
                }
                Twin::Unknown => {}
            }
        }
        let mut removed: Vec<SymbolFact> = base_syms
            .into_iter()
            .filter(|b| pairs.head_of.get(&b.id) == Some(&Twin::Absent))
            .collect();
        removed.sort_by(|a, b| a.id.cmp(&b.id));
        let gone = every_base
            .into_iter()
            .filter(|b| {
                pairs
                    .head_of
                    .get(&b.id)
                    .is_some_and(|t| !matches!(t, Twin::Is(_)))
            })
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
            gone,
            pairs,
            touched,
            changed,
            paths,
            blast: change
                .report
                .symbols
                .iter()
                .map(|s| (s.target.clone(), s))
                .collect(),
            named: RefCell::default(),
            git: Default::default(),
            search_time: std::cell::Cell::new(SEARCH_TIME),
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

    /// The resolved callers of a symbol other than itself.
    fn callers(&self, id: &str) -> Result<Callers> {
        let mut c = Callers::default();
        for ((from, _), calls) in calls(self.head, self.head.edges_to(id, Some(CALLS))?)? {
            if from == id || calls.sites == 0 {
                continue;
            }
            if (self.i.is_test)(file_of(&from)) {
                c.test_sites += calls.sites;
                c.tests.insert(from);
            } else {
                c.sites += calls.sites;
                c.production.insert(from);
            }
        }
        Ok(c)
    }

    /// The lines of the head revision that hold name as a word, in every file git can read: committed, staged, or in the
    /// working tree with untracked files. Ignored files and submodules are not read.
    fn named(&self, name: &str, fold: bool) -> Rc<Named> {
        let key = (name.to_string(), fold);
        if let Some(n) = self.named.borrow().get(&key) {
            return n.clone();
        }
        let started = Instant::now();
        let n = Rc::new(self.search(name, fold));
        let left = self.search_time.get().saturating_sub(started.elapsed());
        self.search_time.set(left);
        self.named.borrow_mut().insert(key, n.clone());
        n
    }

    fn search(&self, name: &str, fold: bool) -> Named {
        let partial = |why: &str| Named {
            partial: Some(why.to_string()),
            ..Named::default()
        };
        if self.search_time.get().is_zero() {
            return partial("the searches reached their time limit");
        }
        // what git reads as a word is at least what an identifier is, for a name of ASCII word characters at its ends
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let whole = word(name.chars().next()) && word(name.chars().next_back());
        let mut args = vec![
            "grep",
            "--no-color",
            "-z",
            "--line-number",
            "--no-column",
            "--fixed-strings",
            "--text",
            "--full-name",
            "--no-textconv",
            "--no-recurse-submodules",
            "--no-heading",
            "--no-break",
            "--no-ext-grep",
            if whole {
                "--word-regexp"
            } else {
                "--no-word-regexp"
            },
            if fold {
                "--ignore-case"
            } else {
                "--no-ignore-case"
            },
        ];
        let revision = match &self.i.change.head {
            Revision::Commit(sha) => format!("{sha}:"),
            _ => String::new(),
        };
        match &self.i.change.head {
            Revision::Commit(sha) => args.extend(["-e", name, sha]),
            Revision::Staged => args.extend(["--cached", "-e", name]),
            Revision::Worktree => args.extend(["--untracked", "-e", name]),
        }
        args.extend(["--", ":(top)", ":(top,exclude,glob)**/.skim/**"]);
        let run = Hardened::new(&self.i.change.repo.top)
            .and_then(|git| git.bounded(&args, self.search_time.get(), SEARCH_BYTES));
        let Ok(run) = run else {
            return partial("git could not be run");
        };
        let mut out = Named {
            partial: match (run.stopped, run.code) {
                (Some(limit), _) => Some(format!("the search reached its {limit} limit")),
                (None, Some(0 | 1)) if run.stderr.is_empty() => None,
                _ => Some("git could not read every file".into()),
            },
            ..Named::default()
        };
        let folded = fold.then(|| name.to_ascii_lowercase());
        for line in run.stdout.split_terminator('\n') {
            let mut parts = line.splitn(3, '\0');
            let found = (|| {
                let path = parts.next()?.strip_prefix(revision.as_str())?;
                Some((path, parts.next()?.parse::<i64>().ok()?, parts.next()?))
            })();
            // a path with a line break in it
            let Some((path, number, text)) = found else {
                out.partial = Some("git named a file that cannot be read back".into());
                continue;
            };
            let dollar = is_typescript_family(language_of(path));
            let times = match &folded {
                Some(f) => times_named(&text.to_ascii_lowercase(), f, dollar),
                None => times_named(text, name, dollar),
            };
            if times > 0 {
                let logical = self.i.change.paths.to_logical(path);
                let shown = logical.clone().unwrap_or_else(|| path.to_string());
                out.lines.push((shown, logical, number, times));
            }
        }
        out
    }

    /// The lines of a file as git holds them in the base or the head revision; None when they cannot be read whole.
    fn text(
        &self,
        texts: &mut HashMap<(bool, String), Option<Rc<Vec<String>>>>,
        base: bool,
        file: &str,
    ) -> Option<Rc<Vec<String>>> {
        texts
            .entry((base, file.to_string()))
            .or_insert_with(|| {
                let change = self.i.change;
                let old = Revision::Commit(change.base.clone());
                let rev = if base { &old } else { &change.head };
                revision_lines(&self.git, &change.repo, &change.paths, rev, file).map(Rc::new)
            })
            .clone()
    }

    /// Whether the base revision marks a head symbol deprecated already: where it was or, when it moved, where the symbol
    /// of its name and text was that is gone from a changed file.
    fn marked_before(
        &self,
        texts: &mut HashMap<(bool, String), Option<Rc<Vec<String>>>>,
        word: &JsRegex,
        id: &str,
    ) -> Result<Before> {
        let olds: Vec<SymbolFact> = match self.pairs.base_of.get(id) {
            Some(Twin::Unknown) => {
                return Ok(Before::Unknown(
                    "which symbol of its name it was cannot be told",
                ));
            }
            Some(Twin::Absent) => {
                let named: Vec<&SymbolFact> = self
                    .gone
                    .iter()
                    .filter(|g| self.pairs.base_paths[&g.id] == self.pairs.head_paths[id])
                    .collect();
                if named.is_empty() {
                    return Ok(Before::Absent);
                }
                let Some(now) = self.head.get_symbol(id)? else {
                    return Ok(Before::Absent);
                };
                // every one it may have been: when they agree on the marker, which of them it was does not matter
                let mut olds: Vec<SymbolFact> = Vec::new();
                for g in named {
                    if self.may_be_moved(g, &now)? {
                        olds.push(g.clone());
                    }
                }
                if olds
                    .iter()
                    .any(|o| self.pairs.head_of[&o.id] == Twin::Unknown)
                {
                    return Ok(Before::Unknown(
                        "a symbol of its name and text elsewhere could not be matched, and whether it moved from there cannot be told",
                    ));
                }
                olds
            }
            _ => {
                let old = self.pairs.before(id).unwrap_or(id);
                self.base.get_symbol(old)?.into_iter().collect()
            }
        };
        let mut answers = BTreeSet::new();
        for o in &olds {
            let Some(lines) = self.text(texts, true, &o.file) else {
                return Ok(Before::Unknown("git could not read its old text"));
            };
            let symbols = self.base.list_symbols(Some(&o.file))?;
            answers.insert(
                lines
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| word.test(t))
                    .any(|(i, _)| {
                        marker_at(&lines, i as i64 + 1, &symbols, language_of(&o.file))
                            == Marker::Of(Some(o.id.clone()))
                    }),
            );
        }
        Ok(match (answers.first(), answers.len()) {
            (Some(true), 1) => Before::Marked,
            (Some(false), 1) => Before::Unmarked,
            _ => Before::Unknown(
                "the change removes a symbol of its name elsewhere, and whether it moved from there cannot be told",
            ),
        })
    }

    /// Whether a line removed inside one symbol of the base and added inside one of the head stayed where it was: both are
    /// at module level, or in the same symbol, which may itself have moved to another file.
    fn stayed(&self, old: &Option<SymbolFact>, new: &Option<SymbolFact>) -> Result<bool> {
        let (Some(b), Some(h)) = (old, new) else {
            return Ok(old.is_none() && new.is_none());
        };
        let (paths, path) = (&self.pairs.base_paths, &self.pairs.head_paths[&h.id]);
        Ok(
            match (&self.pairs.head_of[&b.id], &self.pairs.base_of[&h.id]) {
                (Twin::Is(now), _) => *now == h.id,
                (Twin::Absent, Twin::Absent) => {
                    paths[&b.id] == *path
                        && (self.gone.iter().filter(|g| paths[&g.id] == *path).count() == 1
                            || self.may_be_moved(b, h)?)
                }
                _ => false,
            },
        )
    }

    fn may_be_moved(&self, b: &SymbolFact, h: &SymbolFact) -> Result<bool> {
        let (old, new) = (
            self.base.list_symbols(Some(&b.file))?,
            self.head.list_symbols(Some(&h.file))?,
        );
        Ok(self.pairs.may_be_moved((b, &old), (h, &new)))
    }

    /// The lines that name a symbol without a resolved call or import of it.
    fn loose(&self, id: &str) -> Result<Loose> {
        let mut out = Loose {
            places: vec![],
            tests: 0,
            imports: 0,
            recursive: false,
            partial: None,
        };
        // occurrences the index ties to the symbol, by line: by column where it has references, else one per call
        let mut tied: HashMap<(String, i64), BTreeSet<i64>> = HashMap::new();
        let mut guessed: BTreeSet<(String, i64)> = BTreeSet::new();
        let refs = self.head.refs_to(id)?;
        for r in &refs {
            let at = (r.provenance.file.clone(), r.range.start_line);
            if r.provenance.confidence <= NAME_CONFIDENCE {
                guessed.insert(at);
            } else if r.kind == "call" || r.kind == "import" {
                out.imports += usize::from(r.kind == "import");
                out.recursive |= r.kind == "call" && r.from_id == id;
                tied.entry(at).or_default().insert(r.range.start_col);
            }
        }
        for e in self.head.edges_to(id, Some(CALLS))? {
            if let Some(kind) = witness(&e) {
                // its real calls are where the references are; without any it is no call
                for r in refs
                    .iter()
                    .filter(|r| r.from_id == e.from_id && r.kind == kind)
                {
                    let at = (r.provenance.file.clone(), r.range.start_line);
                    tied.entry(at).or_default().insert(r.range.start_col);
                }
                continue;
            }
            // a reference of the same standing already says where the call names it
            if refs.iter().any(|r| {
                r.from_id == e.from_id
                    && r.kind == "call"
                    && (r.provenance.confidence > NAME_CONFIDENCE || !resolved(&e))
            }) {
                continue;
            }
            let at = (e.provenance.file.clone(), e.provenance.start_line);
            if resolved(&e) {
                tied.entry(at).or_default().insert(0);
            } else {
                guessed.insert(at);
            }
        }
        let symbol = self.head.get_symbol(id)?;
        let named = match &symbol {
            None => Err("the index has no declaration of it"),
            Some(s) if !spelled(&s.name) => Err("calls do not spell its name"),
            Some(s) => Ok(self.named(&s.name, matches!(language_of(&s.file), Some("php" | "sql")))),
        };
        let mut places: BTreeSet<(bool, String, i64)> = BTreeSet::new();
        match named {
            Err(why) => out.partial = Some(why.into()),
            Ok(named) => {
                let s = symbol.as_ref().expect("a named symbol");
                out.partial = named.partial.clone();
                // its declaration: the first line of its range that names it
                let declared = named
                    .lines
                    .iter()
                    .filter(|(_, f, l, _)| {
                        f.as_deref() == Some(s.file.as_str())
                            && (s.range.start_line..=s.range.end_line).contains(l)
                    })
                    .map(|(_, _, l, _)| *l)
                    .min();
                for (shown, file, line, times) in &named.lines {
                    let file = file.clone().unwrap_or_default();
                    let own = usize::from(file == s.file && Some(*line) == declared);
                    let known = tied.get(&(file.clone(), *line)).map_or(0, BTreeSet::len);
                    if *times > own + known {
                        places.insert(((self.i.is_test)(&file), shown.clone(), *line));
                    }
                }
            }
        }
        if out.partial.is_some() {
            places.extend(
                guessed
                    .into_iter()
                    .map(|(f, l)| ((self.i.is_test)(&f), f, l)),
            );
        }
        out.tests = places.iter().filter(|(test, _, _)| *test).count();
        out.places = places
            .into_iter()
            .map(|(_, f, l)| format!("{f}:{l}"))
            .collect();
        Ok(out)
    }

    /// Known to be unchanged by the change: not new, and its text, signature and decorators as in the base. A declaration
    /// the index has no symbol of (an interface property, a file it does not hold) is known only in a file the change
    /// leaves alone.
    fn unchanged(&self, id: &str) -> Result<bool> {
        Ok(project_symbol(id)
            && !self.touched.contains(id)
            && (!self.changed.contains(file_of(id)) || self.head.get_symbol(id)?.is_some()))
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

/// Says in how many callers a call that a claim rests on is matched to its target by name only.
fn guesses(n: usize, call: &str, target: &str) -> Option<String> {
    (n > 0).then(|| {
        format!("in {n} of these callers {call} {target} is matched by name only: whether it calls {target} is not certain")
    })
}

/// change_shape: two or more changed callers of one unchanged symbol each have an added line with a guard word near their
/// call of it. The lines are not read as code: whether one guards the call is left open.
fn change_shape(cx: &mut Cx) -> Result<()> {
    let guard = skim_core::re!(
        r"\b(if|elif|unless|guard|when|match|switch|case|try|catch|except|rescue)\b|\?\?|\?\.|\bunwrap_or|\bor_else\b"
    );
    // by callee: whether the calls before and after the change are resolved, and the added line
    let mut by_callee: BTreeMap<String, Vec<(bool, bool, String)>> = BTreeMap::new();
    for (b, h) in &cx.modified {
        let added: Vec<&(i64, String)> = cx
            .added_lines(&h.file)
            .iter()
            .filter(|(l, t)| *l >= h.range.start_line && *l <= h.range.end_line && guard.test(t))
            .collect();
        if added.is_empty() {
            continue;
        }
        let before = calls(cx.base, cx.base.edges_from(&b.id, Some(&["calls"]))?)?;
        for ((_, t), after) in calls(cx.head, cx.head.edges_from(&h.id, Some(&["calls"]))?)? {
            let old = cx.pairs.before(&t).map(|o| (b.id.clone(), o.to_string()));
            let Some(before) = old.and_then(|o| before.get(&o)) else {
                continue;
            };
            if !cx.unchanged(&t)? {
                continue;
            }
            let (call, known) = after.lines.first_key_value().expect("a call has a line");
            if let Some((l, text)) = added
                .iter()
                .find(|(l, _)| *l >= call - GUARD_BEFORE && *l <= call + GUARD_AFTER)
            {
                by_callee.entry(t).or_default().push((
                    before.known(),
                    *known,
                    at(&h.file, *l, text),
                ));
            }
        }
    }
    for (t, near) in by_callee {
        if near.len() < 2 {
            continue;
        }
        let callers = cx.callers(&t)?;
        let target = display_target(&t);
        let mut uncertainty = vec![
            "whether an added line guards the call, and whether it is new or only moved, is not known".to_string(),
            "a condition may handle what differs between the callers rather than a flaw of the callee".to_string(),
        ];
        uncertainty.extend(guesses(
            near.iter().filter(|(before, _, _)| !before).count(),
            "the call before the change of",
            &target,
        ));
        uncertainty.extend(guesses(
            near.iter().filter(|(_, after, _)| !after).count(),
            "the call of",
            &target,
        ));
        cx.push(
            Check::ChangeShape,
            Some(&t),
            target.clone(),
            format!(
                "{} changed callers of {target} have an added line with a guard word within {GUARD_BEFORE} lines before or {GUARD_AFTER} after their call; {target} itself is unchanged",
                near.len()
            ),
            vec![
                ("changed callers with a guard line", near.len()),
                ("resolved callers", callers.production.len()),
                ("resolved test callers", callers.tests.len()),
            ],
            near.into_iter().map(|(_, _, l)| l).collect(),
            uncertainty,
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
    deprecations(cx)
}

/// What a line that names a deprecation is.
#[derive(Debug, PartialEq)]
enum Marker {
    /// Words in a comment.
    Prose,
    /// A tag, an annotation or an attribute, of this symbol when the text shows which.
    Of(Option<String>),
    /// Code: a warning raised, filtered or named.
    Code,
}

/// What the base revision says of a symbol that head marks deprecated.
enum Before {
    Marked,
    Unmarked,
    /// It has no such symbol, and none of its name is gone.
    Absent,
    Unknown(&'static str),
}

/// Reads a line that names a deprecation in the text of its file: a marker belongs to the declaration it stands before,
/// past the rest of its comment and other attributes, or to the one whose own attributes it is among.
fn marker_at(lines: &[String], line: i64, symbols: &[SymbolFact], lang: Option<&str>) -> Marker {
    let tag =
        skim_core::re!(r"@(?:\w+\.)*[dD]eprecated\b|#\[deprecated\b|\[Obsolete\b|\[\[deprecated\b");
    let n = line as usize - 1;
    let Some(text) = lines.get(n) else {
        return Marker::Of(None);
    };
    let place = tag.exec(text).map(|m| m.start());
    // a block comment is open where it closes before another opens
    let opened = |from: &str| from.find("/*").unwrap_or(usize::MAX);
    let closes = |from: &str| from.find("*/").map(|i| i < opened(from));
    let mut inside = None;
    let here = place.unwrap_or(0);
    if !text[..here].contains("/*") {
        inside = closes(&text[here..]);
        for l in &lines[n + 1..] {
            if inside.is_some() || l.contains("/*") {
                break;
            }
            inside = closes(l);
        }
    }
    let start = Notes {
        block: inside == Some(true),
        ..Notes::default()
    };
    let symbols: Vec<&SymbolFact> = symbols.iter().filter(|s| s.name != MODULE_NAME).collect();
    // the attributes of a declaration whose range holds them
    if let Some(at) = place {
        let mut own: Vec<&&SymbolFact> = symbols
            .iter()
            .filter(|s| (s.range.start_line..=s.range.end_line).contains(&line))
            .filter(|s| {
                let mut notes = Notes::default();
                (s.range.start_line..line).all(|l| {
                    lines
                        .get(l as usize - 1)
                        .is_some_and(|t| notes.read(t, lang).0 == t.len())
                }) && {
                    let (read, comments) = notes.read(text, lang);
                    at < read
                        && !comments
                            .iter()
                            .any(|c| c.contains(&at) && !tagged(text, c, at))
                }
            })
            .collect();
        own.sort_by_key(|s| (s.range.end_line - s.range.start_line, s.id.clone()));
        if let Some(s) = own.first() {
            return Marker::Of(Some(s.id.clone()));
        }
    }
    let mut notes = start;
    let (read, comments) = notes.read(text, lang);
    let comment = |at: usize| comments.iter().find(|c| c.contains(&at));
    let Some(at) = place.filter(|at| *at < read) else {
        // the word itself: in a comment it is prose
        let word = skim_core::re!(r"DeprecationWarning|\bdeprecated\(|[dD]eprecated\b|Obsolete\b");
        let prose = word
            .exec(text)
            .is_some_and(|m| comment(m.start()).is_some());
        return if prose { Marker::Prose } else { Marker::Code };
    };
    if comment(at).is_some_and(|c| !tagged(text, c, at)) {
        return Marker::Prose;
    }
    if read < text.len() {
        return Marker::Of(None);
    }
    let mut closed = !notes.block && comment(at).is_some() && !notes.line_comment;
    for (i, l) in lines.iter().enumerate().skip(n + 1) {
        let mut starting: Vec<&&SymbolFact> = symbols
            .iter()
            .filter(|s| s.range.start_line == i as i64 + 1)
            .collect();
        if !starting.is_empty() && !notes.block && notes.depth == 0 {
            starting.sort_by_key(|s| {
                (
                    std::cmp::Reverse(s.range.end_line),
                    s.range.start_col,
                    s.id.clone(),
                )
            });
            return Marker::Of(Some(starting[0].id.clone()));
        }
        // a second comment is the declaration's own, not this one
        if closed && l.contains("/*") || notes.read(l, lang).0 != l.len() {
            return Marker::Of(None);
        }
        closed |= !notes.block && l.contains("*/");
    }
    Marker::Of(None)
}

/// Whether a tag in a comment opens its line there.
fn tagged(text: &str, comment: &std::ops::Range<usize>, at: usize) -> bool {
    text[comment.start..at]
        .chars()
        .all(|c| c.is_whitespace() || matches!(c, '/' | '*' | '#' | '!'))
}

/// The markers and warnings of a deprecation the change adds. A marker is new when the symbol it stands at was there and
/// had none.
fn deprecations(cx: &mut Cx) -> Result<()> {
    let word = skim_core::re!(
        r"@deprecated\b|#\[deprecated\b|\[Obsolete\b|@Deprecated\b|DeprecationWarning|\bdeprecated\("
    );
    // by target, member and what is said: evidence, and why it is uncertain
    type Said = (String, Option<String>, String);
    let mut said: BTreeMap<Said, (Vec<String>, BTreeSet<String>)> = BTreeMap::new();
    // where a removed line stood, by its text
    let mut removed: Vec<(String, Option<SymbolFact>)> = Vec::new();
    for d in &cx.i.change.diffs {
        let Some(p) = &d.old_path else { continue };
        for (l, t) in d.removed.iter().filter(|(_, t)| word.test(t)) {
            let around = cx.base.symbol_at(p, *l, *l)?;
            removed.push((
                t.trim().to_string(),
                around.filter(|s| s.name != MODULE_NAME),
            ));
        }
    }
    let mut texts: HashMap<(bool, String), Option<Rc<Vec<String>>>> = HashMap::new();
    for d in &cx.files {
        let Some(f) = &d.new_path else { continue };
        for (l, t) in d.added.iter().filter(|(_, t)| word.test(t)) {
            let lines = cx.text(&mut texts, false, f);
            let marker = match &lines {
                Some(lines) => {
                    marker_at(lines, *l, &cx.head.list_symbols(Some(f))?, language_of(f))
                }
                None => Marker::Of(None),
            };
            let (around, around_id) = cx.enclosing(f, *l)?;
            let mut unsure = BTreeSet::new();
            let key = match marker {
                Marker::Prose => continue,
                Marker::Of(Some(id)) => {
                    let target = display_target(&id);
                    let subject = match cx.marked_before(&mut texts, word, &id)? {
                        Before::Marked => continue,
                        Before::Unmarked => {
                            format!("{target} is newly marked deprecated and stays")
                        }
                        Before::Absent => format!("{target} is added already marked deprecated"),
                        Before::Unknown(why) => {
                            unsure.insert(format!(
                                "whether it was marked before is not known: {why}"
                            ));
                            format!("{target} is marked deprecated")
                        }
                    };
                    (target, Some(id), subject)
                }
                other => {
                    let own = match &around_id {
                        Some(id) => cx.head.get_symbol(id)?,
                        None => None,
                    };
                    let same: Vec<usize> = (0..removed.len())
                        .filter(|i| removed[*i].0 == t.trim())
                        .collect();
                    let mut at_home = None;
                    for i in &same {
                        if cx.stayed(&removed[*i].1, &own)? {
                            at_home = Some(*i);
                            break;
                        }
                    }
                    if let Some(i) = at_home {
                        removed.remove(i);
                        continue;
                    }
                    if !same.is_empty() {
                        unsure.insert(
                            "the change removes the same line elsewhere: it may only have moved"
                                .to_string(),
                        );
                    }
                    if other == Marker::Code {
                        let subject = format!(
                            "an added line in {around} names a deprecation; what it deprecates, if anything, is not known"
                        );
                        (around, around_id, subject)
                    } else {
                        let place = format!("{f}:{l}");
                        let subject = format!(
                            "a deprecation marker is added at {place}; what it marks could not be determined"
                        );
                        (place, None, subject)
                    }
                }
            };
            let (evidence, why) = said.entry(key).or_default();
            evidence.push(at(f, *l, t));
            why.extend(unsure);
        }
    }
    for ((target, member, subject), (evidence, why)) in said {
        let mut uncertainty: Vec<String> = why.into_iter().collect();
        uncertainty.extend(cx.consumers_unknown());
        cx.push(
            Check::UnneededCompatShim,
            member.as_deref(),
            target,
            subject,
            vec![],
            evidence,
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
        let new = cx.callers(&n.id)?;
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
                let mut old = cx.callers(&o.id)?;
                let by_new = old.production.remove(&n.id);
                let (old_loose, new_loose) = (cx.loose(&o.id)?, cx.loose(&n.id)?);
                let mut uncertainty = vec![
                    "the names suggest a successor; the two may serve different needs".to_string(),
                ];
                if by_new {
                    uncertainty.push("the new one itself calls the old one".into());
                } else if old.production.is_empty()
                    && old.tests.is_empty()
                    && old_loose.places.is_empty()
                {
                    if !o.decorators.is_empty() || !cx.head.entry_points_of(&o.id)?.is_empty() {
                        uncertainty.push("a decorator or a framework may call the old one".into());
                    } else if o.kind == "method" {
                        // a library calls it by a name only its own source spells: io.Reader, a visitor, render
                        uncertainty.push(
                            "no caller of the old one is resolved; as a method it may be called through a base type, an interface or a framework".into(),
                        );
                    } else if old_loose.partial.is_none() && old_loose.imports > 0 {
                        uncertainty.push("the old one is imported; no call of it is resolved and no other line names it".into());
                    } else if old_loose.partial.is_none() && old_loose.recursive {
                        uncertainty.push("only the old one itself calls it".into());
                    } else if old_loose.partial.is_none() && o.name.is_ascii() {
                        uncertainty.push(
                            "the old path has no caller left: its name stands nowhere else in the text git reads at head. It may only be left to delete, unless it is called under another name or one built at run time".into(),
                        );
                    }
                }
                uncertainty.extend(old_loose.text(&display_target(&o.id)));
                uncertainty.extend(new_loose.text(&display_target(&n.id)));
                uncertainty.extend(cx.consumers_unknown());
                let target = display_target(&n.id);
                cx.push(
                    Check::HalfMigratedIntermediateState,
                    Some(&n.id),
                    target.clone(),
                    format!(
                        "{target} is added beside {}, which stays: the old one has {} resolved caller(s) and {} in tests, the new one {} and {}",
                        display_target(&o.id),
                        old.production.len(),
                        old.tests.len(),
                        new.production.len(),
                        new.tests.len()
                    ),
                    [
                        Some(("old resolved callers", old.production.len())),
                        Some(("old resolved test callers", old.tests.len())),
                        old_loose.fact("old unresolved lines"),
                        Some(("new resolved callers", new.production.len())),
                        Some(("new resolved test callers", new.tests.len())),
                        new_loose.fact("new unresolved lines"),
                    ]
                    .into_iter()
                    .flatten()
                    .collect(),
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
    // by layer and wrapped symbol: the rerouted callers, each with whether its call of the wrapped symbol before the
    // change and its call of the layer are resolved; and whether the layer's own call is
    type Rerouted = (bool, BTreeMap<String, (bool, bool)>);
    let mut layers: BTreeMap<(String, String), Rerouted> = BTreeMap::new();
    for (b, h) in &cx.modified {
        let before = calls(cx.base, cx.base.edges_from(&b.id, Some(&["calls"]))?)?;
        let after = calls(cx.head, cx.head.edges_from(&h.id, Some(&["calls"]))?)?;
        for ((_, w), layer) in after.iter().filter(|((_, w), _)| added.contains_key(w)) {
            for ((_, t), own) in calls(cx.head, cx.head.edges_from(w, Some(&["calls"]))?)? {
                let old = cx.pairs.before(&t).map(|o| (b.id.clone(), o.to_string()));
                let Some(old) = old.and_then(|o| before.get(&o)) else {
                    continue;
                };
                if cx.unchanged(&t)? && !after.contains_key(&(h.id.clone(), t.clone())) {
                    let (inner, callers) = layers.entry((w.clone(), t)).or_default();
                    *inner = own.known();
                    callers.insert(h.id.clone(), (old.known(), layer.known()));
                }
            }
        }
    }
    for ((w, t), (inner, callers)) in layers {
        let mut left = cx.callers(&t)?;
        left.production.remove(&w);
        let loose = cx.loose(&t)?;
        let layer = &added[&w];
        let mut evidence = vec![decl(layer)];
        for c in callers.keys() {
            if let Some(s) = cx.head.get_symbol(c)?
                && let Some((l, text)) = cx.added_lines(&s.file).iter().find(|(l, x)| {
                    *l >= s.range.start_line && *l <= s.range.end_line && x.contains(&layer.name)
                })
            {
                evidence.push(at(&s.file, *l, text));
            }
        }
        let (wt, tt) = (display_target(&w), display_target(&t));
        let mut uncertainty = vec!["a new layer may add a real responsibility (mapping, logging, policy) rather than hide a flaw of the code it wraps".to_string()];
        uncertainty.extend(guesses(
            callers.values().filter(|(old, _)| !old).count(),
            "the call before the change of",
            &tt,
        ));
        uncertainty.extend(guesses(
            callers.values().filter(|(_, new)| !new).count(),
            "the call of",
            &wt,
        ));
        if !inner {
            uncertainty.push(format!("the call {wt} makes of {tt} is matched by name only: whether it calls {tt} is not certain"));
        }
        uncertainty.extend(loose.text(&tt));
        cx.push(
            Check::AccommodationLayerWorkaround,
            Some(&w),
            wt.clone(),
            format!(
                "{wt} is added over unchanged {tt}: {} caller(s) now call it instead",
                callers.len()
            ),
            [
                Some(("rerouted callers", callers.len())),
                Some(("resolved direct callers left", left.production.len())),
                Some(("resolved direct test callers left", left.tests.len())),
                loose.fact("unresolved lines"),
            ]
            .into_iter()
            .flatten()
            .collect(),
            evidence,
            uncertainty,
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
        let (mut calls, mut test_calls) = (0, 0);
        let mut consumers: BTreeSet<String> = BTreeSet::new();
        for m in &members {
            let c = cx.callers(&m.id)?;
            calls += c.sites;
            test_calls += c.test_sites;
            consumers.extend(
                c.production
                    .iter()
                    .chain(&c.tests)
                    .map(|id| file_of(id).to_string())
                    .filter(|f| *f != a.file),
            );
        }
        let test_consumers = consumers.iter().filter(|f| (cx.i.is_test)(f)).count();
        let consumers = consumers.len() - test_consumers;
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
                "{target} is a new abstraction with {} implementation(s), {calls} resolved call site(s) in {consumers} other file(s), and {test_calls} in {test_consumers} test file(s)",
                owners.len()
            ),
            vec![
                ("implementations", owners.len() - tests),
                ("test implementations", tests),
                ("members", members.len()),
                ("resolved call sites", calls),
                ("resolved test call sites", test_calls),
                ("resolved consumer files", consumers),
                ("resolved test consumer files", test_consumers),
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
        let products: Vec<(String, bool)> =
            calls(cx.head, cx.head.edges_from(&f.id, Some(CALLS))?)?
                .into_iter()
                .map(|((_, t), c)| (t, c.known()))
                .filter(|(t, _)| project_symbol(t))
                .collect();
        let [(product, known)] = &products[..] else {
            continue;
        };
        let mut uncertainty =
            vec!["a factory may hide construction a caller should not know".to_string()];
        if !known {
            uncertainty.push(format!(
                "its product is matched by name only: whether it makes {} is not certain",
                display_target(product)
            ));
        }
        let callers = cx.callers(&f.id)?;
        let target = display_target(&f.id);
        cx.push(
            Check::OverAbstractionCeremony,
            Some(&f.id),
            target.clone(),
            format!(
                "{target} is a new factory with one product, {}, and {} resolved call site(s), {} in tests",
                display_target(product),
                callers.sites,
                callers.test_sites
            ),
            vec![
                ("products", 1),
                ("resolved call sites", callers.sites),
                ("resolved test call sites", callers.test_sites),
            ],
            vec![decl(f)],
            uncertainty,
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

    fn symbol(id: &str, start: i64, end: i64, hash: &str) -> SymbolFact {
        SymbolFact {
            id: id.into(),
            kind: "function".into(),
            name: id.rsplit(['#', '.']).next().unwrap().into(),
            file: file_of(id).into(),
            range: skim_core::model::Range {
                start_line: start,
                start_col: 1,
                end_line: end,
                end_col: 2,
            },
            exported: true,
            signature: String::new(),
            body_hash: hash.into(),
            decorators: vec![],
            concealed: String::new(),
        }
    }

    /// Which symbol a line that names a deprecation marks, by language; "" is a marker of something unknown.
    #[test]
    fn a_marker_is_read_with_its_comment_and_its_declaration() {
        // language, text, line of the marker, line and end of the declaration f, what it is
        let cases: &[(&str, &str, i64, (i64, i64), Option<&str>)] = &[
            (
                "typescript",
                "/** @deprecated */\nexport function f() {}",
                1,
                (2, 2),
                Some("f"),
            ),
            (
                "typescript",
                "/**\n * A.\n * @deprecated x\n * more\n */\n@Input()\nf() {}",
                3,
                (6, 7),
                Some("f"),
            ),
            (
                "typescript",
                "/** @deprecated */\n\n/** Of f. */\nfunction f() {}",
                1,
                (4, 4),
                Some(""),
            ),
            (
                "typescript",
                "/** @deprecated */\nconst x = 1;\nfunction f() {}",
                1,
                (3, 3),
                Some(""),
            ),
            (
                "typescript",
                "/** Not @deprecated. */\nfunction f() {}",
                1,
                (2, 2),
                None,
            ),
            (
                "java",
                "@Deprecated\n@Other(a = {1, 2})\nvoid f() {}",
                1,
                (1, 3),
                Some("f"),
            ),
            (
                "rust",
                "#[deprecated(\n    note = \"use ] g\"\n)]\n#[inline]\nfn f() {}",
                1,
                (5, 5),
                Some("f"),
            ),
            (
                "csharp",
                "[Obsolete(\"x\")]\npublic void f() {}",
                1,
                (1, 2),
                Some("f"),
            ),
            ("cpp", "[[deprecated]]\nvoid f();", 1, (2, 2), Some("f")),
        ];
        for (lang, text, line, (start, end), want) in cases {
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            let s = [symbol("a#f", *start, *end, "h")];
            let want = match want {
                None => Marker::Prose,
                Some("") => Marker::Of(None),
                Some(_) => Marker::Of(Some("a#f".into())),
            };
            assert_eq!(
                marker_at(&lines, *line, &s, Some(lang)),
                want,
                "{lang}: {text}"
            );
        }
        let py: Vec<String> =
            "def f():\n    warnings.warn('x', DeprecationWarning)\n    # a DeprecationWarning\n"
                .lines()
                .map(str::to_string)
                .collect();
        let s = [symbol("a#f", 1, 2, "h")];
        assert_eq!(marker_at(&py, 2, &s, Some("python")), Marker::Code);
        assert_eq!(marker_at(&py, 3, &s, Some("python")), Marker::Prose);
    }
}
