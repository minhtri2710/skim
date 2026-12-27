//! skim radar: differences between peers. A peer group is a set of symbols the indexed facts give one role: the
//! handlers of one entry-point kind in one project and language, or the overrides of one base method. Radar learns the
//! group's norms (the call it leads with, the calls most members make, the options they pass to a shared callee, the
//! guards they put before it) and reports members that break one, with the denominator, support, counterexamples, the
//! confidence of the facts and the source lines it rests on. These are statistical anomalies, never rule findings: they
//! do not reach skim check, its gates or its exit codes. Where the facts are absent nothing is inferred: small groups,
//! languages without statement analysis (options, guards) and languages without peer facts are listed as omissions.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

mod go_types;
mod library;

use crate::config::{Expected, Radar};
use crate::error::Result;
use crate::rules::metrics::{
    Extent, FUNCTION_KINDS, Measurement, Metrics, body_alone, body_tokens, extents, line_starts,
    may_hold, measure, measure_extents, shared,
};
use crate::slice::go_args::{Arg, Gap, OptionCall, Type, Value};
use crate::slice::graph::{CallGraph, Direction, REGISTRATION_KINDS};
use crate::slice::source::SourceView;
use crate::slice::stmt::Reason;
use crate::slice::target::display_target;
use crate::store::Store;
use skim_core::jsre::JsRegex;
use skim_core::model::{EntryPointFact, FileFact, SymbolFact};
use skim_core::output::packet::Support;

/// What puts functions in a peer group.
const PEERS: [&str; 4] = [ENTRY_POINTS, "overrides", PACKAGE_EXPORTS, BIN_COMMANDS];
const ENTRY_POINTS: &str = "entry points";
const PACKAGE_EXPORTS: &str = "package exports";
const BIN_COMMANDS: &str = "bin commands";
/// Calls followed to find the effects a member reaches.
const EFFECT_DEPTH: usize = 3;
/// A member this many times the group median, in lines or callees, is a complexity candidate...
const COMPLEXITY_FACTOR: f64 = 3.0;
/// ...when it also has at least this many lines or callees.
const MIN_LINES: i64 = 20;
const MIN_CALLEES: usize = 8;
/// The confidence a strong anomaly needs: every call edge it rests on resolved by scope or better.
const STRONG_CONFIDENCE: f64 = 0.85;
/// Lines of a file read for a generated-code marker.
const HEADER_LINES: usize = 5;
/// Languages whose call options radar reads: keyword arguments (python), object-literal options (TS/JS), and the
/// fields of a struct literal or resolved functional options (Go).
pub const OPTION_LANGUAGES: &[&str] = &["python", "typescript", "javascript", "go"];
/// Identical bodies shorter than this many lines (a delegation or an accessor written the same way twice) are counted,
/// not listed: the minimum-size idea of copy-paste detectors.
const MIN_DUPLICATE_LINES: i64 = 3;
/// Conventions for measured complexity (the threshold gocyclo users and SonarSource's cognitive complexity rule use,
/// and a nesting depth that hides the flow): a function at one is listed, never a defect.
pub const CYCLOMATIC_AT: u32 = 15;
pub const COGNITIVE_AT: u32 = 15;
pub const NESTING_AT: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The member lacks the call its peers lead with.
    MissingLeading,
    /// The member makes the peers' leading call, but after another call.
    LateLeading,
    /// The member calls a shared callee without an option its peers pass.
    CallOption,
    /// The member calls a shared callee with no condition before it, where its peers guard it.
    Guard,
    /// The member lacks another call most peers make.
    MissingCall,
    /// The member reaches an effect kind few peers reach.
    ExtraEffect,
    /// The member is far larger than its peers (lines or callees).
    Complexity,
    /// Functions with one body (identical tokens, comments aside), project-wide.
    Duplicate,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::MissingLeading => "missing-leading-call",
            Kind::LateLeading => "late-leading-call",
            Kind::CallOption => "call-option",
            Kind::Guard => "guard",
            Kind::MissingCall => "missing-call",
            Kind::ExtraEffect => "extra-effect",
            Kind::Complexity => "complexity",
            Kind::Duplicate => "duplicate",
        }
    }

    pub const ALL: [Kind; 8] = [
        Kind::MissingLeading,
        Kind::LateLeading,
        Kind::CallOption,
        Kind::Guard,
        Kind::MissingCall,
        Kind::ExtraEffect,
        Kind::Complexity,
        Kind::Duplicate,
    ];

    /// Kinds that can be strong: a norm of the group's control flow broken on precise facts.
    fn can_be_strong(self) -> bool {
        matches!(
            self,
            Kind::MissingLeading | Kind::LateLeading | Kind::CallOption | Kind::Guard
        )
    }

    /// The radar view that shows the kind.
    pub fn view(self) -> &'static str {
        match self {
            Kind::Complexity => "complexity",
            Kind::Duplicate => "hygiene",
            _ => "outliers",
        }
    }
}

/// One claim about one member of a group.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub kind: Kind,
    pub group: String,
    pub target: String,
    /// The member's symbol id.
    pub member: String,
    /// What the claim is about: the call, "callee without option", the effect kind, the size.
    pub subject: String,
    /// Peers that follow the norm, of the peers that could (the member itself never counts).
    pub support: usize,
    pub of: usize,
    /// Peers that, like this member, do not follow the norm (at most three, sorted).
    pub counterexamples: Vec<String>,
    /// Lowest provenance confidence of the call edges the claim rests on.
    pub confidence: f64,
    /// A well-supported anomaly on precise facts; else a hypothesis. Neither is a defect.
    pub strong: bool,
    /// Why the claim is uncertain.
    pub uncertainty: Vec<String>,
    /// How far the facts settle the claim: inconclusive when a gap in them may hide what the member lacks, partial
    /// when the measured difference holds and only its meaning is open. A System-1 verdict never changes it.
    pub status: Support,
    /// Source lines the claim rests on: the member's call and a peer's (file:line text).
    pub evidence: Vec<String>,
    /// The note of the expected exception it matches.
    pub expected: Option<String>,
}

/// A norm of a group: what at least the support share of its members do.
#[derive(Clone, Debug, PartialEq)]
pub struct Norm {
    /// leading, call, option, guard
    pub kind: &'static str,
    pub subject: String,
    pub support: usize,
    pub of: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub label: String,
    /// Distinct bodies after exclusions: the denominator of the group.
    pub n: usize,
    pub members: Vec<String>,
    pub excluded: Vec<(String, &'static str)>,
    pub norms: Vec<Norm>,
    /// Members with a call skim could not resolve: a missing call may hide behind it.
    pub unresolved: Vec<String>,
    pub median_lines: f64,
    pub median_callees: f64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RadarReport {
    pub groups: Vec<Group>,
    pub candidates: Vec<Candidate>,
    /// What was not analyzed, and why.
    pub omissions: Vec<String>,
}

/// What radar needs from the workspace besides the facts.
pub struct Inputs<'a, 'w> {
    pub scope: &'a dyn Fn(&str) -> bool,
    /// Why a file is a test file (config::TestFiles::why); None for other files.
    pub is_test: &'a dyn Fn(&str) -> Option<&'static str>,
    /// A project file's text, for the generated-code marker.
    pub read: &'a dyn Fn(&str) -> Option<String>,
    /// The project of a logical path ("" for the implicit one).
    pub project: &'a dyn Fn(&str) -> String,
    /// Statement analysis, for call options and guards.
    pub source: &'a SourceView<'w>,
    /// Only the groups this symbol id is a member of (a brief's peers); None for every group.
    pub member: Option<&'a str>,
}

/// One callee of a member, from every line that calls it.
struct CallInfo {
    /// The first call's line and text (None without statement analysis).
    line: i64,
    text: Option<String>,
    confidence: f64,
    /// What each line's call passes, in line order.
    reads: Vec<CallRead>,
    /// The first condition deciding whether the calls run, as file:line text; Some(None) when every call is
    /// unconditional; None without statement analysis, or when only some calls are conditional.
    guard: Option<Option<String>>,
}

/// The call of a callee on one line.
struct CallRead {
    line: i64,
    text: Option<String>,
    /// Options passed; None when not read (language or call shape). A functional option is the id of the function it
    /// resolves to, any other its name (option_name shows it).
    options: Option<BTreeSet<String>>,
    /// Go: the statements before the call that built the options it passes (line, text).
    built: Vec<(usize, String)>,
    /// Why the options of the call are not read.
    gap: Option<Gap>,
    /// The argument slots each option was written in (Slots).
    field_slots: Slots,
    /// The argument slots given a value whose options are not read: an option a peer writes there is not known to be
    /// absent.
    opaque: BTreeSet<usize>,
    /// Every slot from this one on may hold anything (a spread before it).
    opaque_from: usize,
}

/// The argument slots an option is written in: the position of the literal that holds it, or for a python keyword the
/// first position a positional argument could pass it in.
type Slots = BTreeMap<String, BTreeSet<usize>>;

struct Member {
    symbol: SymbolFact,
    target: String,
    calls: BTreeMap<String, CallInfo>,
    decorators: BTreeSet<String>,
    effects: BTreeMap<String, f64>,
    /// What its callees reach within EFFECT_DEPTH calls, by target.
    reaches: BTreeSet<String>,
    /// Calls skim could not resolve: (line, the name called).
    unresolved: Vec<(i64, String)>,
    statements: bool,
}

impl CallRead {
    /// Whether the call passes an option: None when its options are not read, or when it gives a value that was not read
    /// in a slot where a peer writes the option (written: those slots).
    fn has_option(&self, option: &str, written: &BTreeSet<usize>) -> Option<bool> {
        let options = self.options.as_ref()?;
        if options.contains(option) {
            return Some(true);
        }
        written
            .iter()
            .all(|s| !self.opaque.contains(s) && *s < self.opaque_from)
            .then_some(false)
    }
}

impl CallInfo {
    /// Whether the calls pass an option: true when each does, false when each was read and none does.
    fn has_option(&self, option: &str, written: &BTreeSet<usize>) -> Option<bool> {
        let mut each = self.reads.iter().map(|r| r.has_option(option, written));
        let first = each.next()??;
        each.all(|x| x == Some(first)).then_some(first)
    }

    /// The options any call passes.
    fn options(&self) -> impl Iterator<Item = &String> {
        self.reads
            .iter()
            .filter_map(|r| r.options.as_ref())
            .flatten()
    }

    fn slots_of(&self, option: &str) -> BTreeSet<usize> {
        self.reads
            .iter()
            .filter_map(|r| r.field_slots.get(option))
            .flatten()
            .copied()
            .collect()
    }

    /// Why it is not known whether the calls pass an option; None when no call was read.
    fn why_unread(&self, option: &str) -> Option<Gap> {
        self.reads.iter().find_map(|r| r.gap).or_else(|| {
            if self.options().any(|o| o == option) {
                Some(Gap::Mixed)
            } else {
                self.reads
                    .iter()
                    .any(|r| r.options.is_some())
                    .then_some(Gap::Unlike)
            }
        })
    }
}

/// The argument slots in which members write an option of a callee.
fn written_in(members: &[Member], callee: &str, option: &str) -> BTreeSet<usize> {
    members
        .iter()
        .filter_map(|m| m.calls.get(callee))
        .flat_map(|c| c.slots_of(option))
        .collect()
}

/// An option as shown: its short name, or the function it is when another option seen has the same short name.
fn option_name<'o>(option: &str, seen: impl IntoIterator<Item = &'o String>) -> String {
    let short = callee_name(option);
    if seen
        .into_iter()
        .any(|o| o != option && callee_name(o) == short)
    {
        display_target(option)
    } else {
        short.to_string()
    }
}

impl Member {
    /// The callees of the lowest call line.
    fn leading(&self) -> BTreeSet<&String> {
        let first = self.calls.values().map(|c| c.line).min();
        self.calls
            .iter()
            .filter(|(_, c)| Some(c.line) == first)
            .map(|(k, _)| k)
            .collect()
    }

    /// The call as one evidence line: a call written over several lines is joined by single spaces.
    fn call_line(&self, callee: &str) -> String {
        let c = &self.calls[callee];
        let text = c.text.as_deref().unwrap_or(callee);
        format!(
            "{}:{} {}",
            self.symbol.file,
            c.line,
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    }

    /// Each call, after the statements that built its options, as evidence lines.
    fn option_lines(&self, callee: &str) -> Vec<Vec<String>> {
        let at = |line: i64, text: &str| {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("{}:{line} {text}", self.symbol.file)
        };
        self.calls[callee]
            .reads
            .iter()
            .map(|r| {
                r.built
                    .iter()
                    .map(|(line, text)| at(*line as i64, text))
                    .chain([at(r.line, r.text.as_deref().unwrap_or(callee))])
                    .collect()
            })
            .collect()
    }
}

fn generated(text: &str) -> bool {
    text.lines()
        .take(HEADER_LINES)
        .any(|l| l.contains("DO NOT EDIT") || l.contains("@generated"))
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    if v.len() % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2.0
    }
}

fn file_of(id: &str) -> &str {
    &id[..id.find('#').unwrap_or(id.len())]
}

/// The name a call site uses for a callee id: the last segment of its qualified name.
fn callee_name(id: &str) -> &str {
    let q = id.rsplit('#').next().unwrap_or(id);
    q.rsplit('.').next().unwrap_or(q)
}

/// The arguments of the last argument list of a call's text (f(a).g(b, c) gives b, c), split at top-level commas,
/// comments left out; None when the text does not close its strings and brackets.
fn arguments(language: &str, call: &str) -> Option<Vec<String>> {
    let mut last = None;
    let mut rest = call;
    while let Some(open) = rest.find('(') {
        let (args, after) = argument_list(language, &rest[open + 1..])?;
        last = Some(args);
        rest = after;
    }
    Some(last.unwrap_or_default())
}

/// The arguments up to the bracket that closes the list, and the text after it.
fn argument_list<'t>(language: &str, text: &'t str) -> Option<(Vec<String>, &'t str)> {
    let mut out = Vec::new();
    let (mut depth, mut cur, mut quote) = (0i32, String::new(), None::<char>);
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' {
                if let Some((_, n)) = chars.next() {
                    cur.push(n);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        let comment = if language == "python" {
            (c == '#').then_some("\n")
        } else if text[i..].starts_with("//") {
            Some("\n")
        } else if text[i..].starts_with("/*") {
            Some("*/")
        } else {
            None
        };
        if let Some(close) = comment {
            let stop = i + text[i..].find(close)? + close.len();
            while chars.next_if(|(j, _)| *j < stop).is_some() {}
            continue;
        }
        match c {
            '"' | '\'' | '`' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' if depth == 0 => {
                if !cur.trim().is_empty() {
                    out.push(cur);
                }
                let args = out.into_iter().map(|a: String| a.trim().to_string());
                return Some((args.collect(), &text[i + 1..]));
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    None
}

/// What a python or TS/JS call passes as options, and the slots whose value was not read.
#[derive(Debug, PartialEq)]
struct TextRead {
    options: BTreeSet<String>,
    slots: Slots,
    opaque: BTreeSet<usize>,
    opaque_from: usize,
}

/// The options a call passes: python keyword arguments, or the keys of TS/JS object-literal arguments. Any other
/// argument is a slot not read: a positional python argument may be the parameter a peer names, a TS/JS value may be
/// the object a peer writes out, and what a spread holds is unknown. None when the text is not read.
fn options_of(language: &str, call: &str) -> Option<TextRead> {
    let mut r = TextRead {
        options: BTreeSet::new(),
        slots: BTreeMap::new(),
        opaque: BTreeSet::new(),
        opaque_from: usize::MAX,
    };
    let mut positional = 0;
    for (i, arg) in arguments(language, call)?.into_iter().enumerate() {
        if language == "python" {
            if let Some(m) = skim_core::re!(r"^([A-Za-z_][A-Za-z0-9_]*)\s*=(?!=)").exec(&arg) {
                let name = m.get(1).unwrap_or_default();
                r.slots.entry(name.clone()).or_default().insert(positional);
                r.options.insert(name);
            } else if arg.starts_with("**") {
                r.opaque_from = 0;
            } else if arg.starts_with('*') {
                r.opaque_from = r.opaque_from.min(positional);
            } else {
                r.opaque.insert(positional);
                positional += 1;
            }
            continue;
        }
        if arg.starts_with("...") {
            // the positions of the arguments after it are unknown
            r.opaque_from = i;
            break;
        }
        let Some(inner) = arg.strip_prefix('{').and_then(|a| a.strip_suffix('}')) else {
            r.opaque.insert(i);
            continue;
        };
        for key in arguments(language, &format!("({inner})"))? {
            match skim_core::re!(r"^([A-Za-z_$][A-Za-z0-9_$]*)\s*(:|$)").exec(&key) {
                Some(m) => {
                    let name = m.get(1).unwrap_or_default();
                    r.slots.entry(name.clone()).or_default().insert(i);
                    r.options.insert(name);
                }
                // a spread, a computed or quoted key, a method
                None => {
                    r.opaque.insert(i);
                }
            }
        }
    }
    Some(r)
}

/// The parameter types of a Go function signature in order, and the text after the parameter list; None when the text
/// is not a Go func signature. Names sharing a type (a, b int) each get it.
fn go_parameters(signature: &str) -> Option<(Vec<String>, &str)> {
    let rest = signature.strip_prefix("func")?;
    // a method's receiver comes first: a name and the parameter list follow it, not a result type
    let head = skim_core::re!(r"^\s*\([^()]*\)\s*(?!(?:chan|func)\b)[^\s()[\]{}.,*]+\s*(?=\()")
        .exec(rest)
        .and_then(|m| m.get(0))
        .map_or(0, |m| m.len());
    let rest = &rest[head..];
    let (params, result) = argument_list("go", &rest[rest.find('(')? + 1..])?;
    // the name before a parameter's type; a type of several words (chan int, func(int) error) starts with none
    let name = |p: &str| {
        skim_core::re!(r"^(?!(?:chan|func|interface|map|struct)\b)[^\s()[\]{}.,*<]+\s+(?=\S)")
            .exec(p)
            .and_then(|m| m.get(0))
            .map(|m| m.len())
    };
    let named = params.iter().any(|p| name(p).is_some());
    let mut types: Vec<String> = Vec::with_capacity(params.len());
    let mut shared: Option<String> = None;
    for p in params.iter().rev() {
        let t = if !named {
            p.clone()
        } else if let Some(n) = name(p) {
            let t = p[n..].to_string();
            shared = Some(t.clone());
            t
        } else {
            shared.clone()?
        };
        types.push(t);
    }
    types.reverse();
    Some((types, result))
}

/// What a Go parameter slot of a callee takes, by the index's facts about its type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// A project struct (through a pointer): its fields are options.
    Struct,
    /// A predeclared type, a slice, map, channel, interface or struct type: data.
    Data,
    /// A named type the index does not place in the project (a func type declared there included): a struct whose fields
    /// a value passed there hides, or an option type.
    Foreign,
    /// A func type or a project type that is not a struct.
    Other,
}

/// What a Go call passes as options: the fields and the functions of functional options, the slots each field was
/// written in, the slots given a value whose fields are not read, the lowest confidence of the options' calls and the
/// statements that built them before the call.
#[derive(Debug, PartialEq)]
struct GoRead {
    options: BTreeSet<String>,
    field_slots: Slots,
    opaque: BTreeSet<usize>,
    confidence: f64,
    built: Vec<(usize, String)>,
    /// An option function not seen to build its option stands beside those read.
    gap: Option<Gap>,
}

/// The parameter slots of an indexed Go function, each with whether it is variadic; None when its syntax gives no
/// slots. A named type is a project struct when the index refers its name there to one.
fn go_slots(
    store: &Store,
    source: &SourceView,
    structs: &GoCallees,
    callee: &SymbolFact,
) -> Result<Option<Vec<(Slot, bool)>>> {
    if let Some(kept) = structs.slots.borrow().get(&callee.id) {
        return Ok(kept.clone());
    }
    let slots = match source.go_params(callee)? {
        Some(params) => Some(slots_of(store, structs.get(store)?, callee, &params)?),
        None => None,
    };
    structs
        .slots
        .borrow_mut()
        .insert(callee.id.clone(), slots.clone());
    Ok(slots)
}

/// Whether an option function is seen to build one option of its own (go_args::builds_option).
fn builds_option(
    store: &Store,
    source: &SourceView,
    structs: &GoCallees,
    id: &str,
) -> Result<bool> {
    if let Some(kept) = structs.builds.borrow().get(id) {
        return Ok(*kept);
    }
    let builds = match store.get_symbol(id)? {
        Some(s) if s.file.ends_with(".go") => {
            let types = match structs.types.get() {
                Some(t) => t,
                None => {
                    let files = store.files()?;
                    structs
                        .types
                        .get_or_init(|| go_types::GoTypes::new(source, &files))
                }
            };
            source
                .go_declaration(&s, |f, _| {
                    crate::slice::go_args::builds_option(
                        f,
                        &|name| types.is_type(source, &s.file, name),
                        &types.reaches(source, &s.file, f),
                    )
                })?
                .unwrap_or(false)
        }
        _ => false,
    };
    structs.builds.borrow_mut().insert(id.to_string(), builds);
    Ok(builds)
}

fn slots_of(
    store: &Store,
    structs: &HashSet<String>,
    callee: &SymbolFact,
    params: &[crate::slice::go_args::Param],
) -> Result<Vec<(Slot, bool)>> {
    let refs = store.refs_from(&callee.id)?;
    Ok(params
        .iter()
        .map(|p| {
            let slot = match p.ty {
                Type::Data
                | Type::Named {
                    predeclared: true, ..
                } => Slot::Data,
                Type::Func => Slot::Other,
                Type::Named { line, col, .. } => {
                    let to = refs.iter().find(|r| {
                        r.kind == "type"
                            && r.range.start_line == line as i64
                            && r.range.start_col == col as i64
                    });
                    match to {
                        Some(r) if structs.contains(&r.to_id) => Slot::Struct,
                        Some(_) => Slot::Other,
                        None => Slot::Foreign,
                    }
                }
            };
            (slot, p.variadic)
        })
        .collect())
}

/// The options a Go call passes, read from its arguments (slice::go_args): the field names of a keyed struct literal,
/// or of a local struct built in straight-line code before the call, passed where the callee takes a project struct,
/// and the functional options in a variadic slot, written at the call or in a local list built the same way and spread
/// into it. Each option resolves where it is called to one function (resolved: the confidence of the one target a name
/// called on a line resolves to, when that function is seen to build its option). A variadic slot of data or of a project struct holds no functional options. A value
/// that is not read leaves its slot opaque, whatever the slot's type: it may hold the fields a peer writes there. Err
/// is why the options are not comparable; for a callee without slots (not indexed) only literals are read.
fn go_options(
    args: std::result::Result<Vec<Arg>, Gap>,
    slots: Option<&[(Slot, bool)]>,
    resolved: &dyn Fn(&str, usize) -> std::result::Result<(String, f64), Gap>,
) -> std::result::Result<GoRead, Gap> {
    let args = args?;
    let mut out = BTreeSet::new();
    let mut field_slots = Slots::new();
    let mut opaque = BTreeSet::new();
    let mut confidence = 1.0f64;
    let mut built: Vec<(usize, String)> = Vec::new();
    let mut literal = false;
    let mut gap = None;
    // a functional option is written in the variadic slot; one not read leaves that slot opaque
    let mut option = |o: &OptionCall,
                      at: usize,
                      out: &mut BTreeSet<String>,
                      slots: &mut Slots,
                      opaque: &mut BTreeSet<usize>|
     -> std::result::Result<(), Gap> {
        if o.local {
            return Err(Gap::Unresolved);
        }
        match resolved(&o.name, o.line) {
            Ok((id, sure)) => {
                confidence = confidence.min(sure);
                slots.entry(id.clone()).or_default().insert(at);
                out.insert(id);
            }
            Err(Gap::Opaque) => {
                gap = Some(Gap::Opaque);
                opaque.insert(at);
            }
            Err(other) => return Err(other),
        }
        Ok(())
    };
    // one call may fill several parameters: f(g())
    let single = slots.map_or(0, |s| s.iter().filter(|(_, variadic)| !variadic).count());
    if args.len() < single {
        return Err(Gap::Computed);
    }
    for (i, arg) in args.into_iter().enumerate() {
        let variadic = slots.is_some_and(|s| s.last().is_some_and(|s| s.1));
        let at = slots.map_or(i, |s| if variadic { i.min(s.len() - 1) } else { i });
        if let Arg::Literal(fields) = arg {
            literal = true;
            for f in fields? {
                field_slots.entry(f.clone()).or_default().insert(at);
                out.insert(f);
            }
            continue;
        }
        let Some(slots) = slots else {
            if matches!(arg, Arg::Spread(_)) {
                return Err(Gap::Other);
            }
            opaque.insert(at);
            continue;
        };
        let slot = slots.get(at).map_or(Slot::Other, |s| s.0);
        let in_variadic = variadic && at + 1 == slots.len();
        match arg {
            // a variadic of data or of project structs; a named type outside the index may be an option type
            _ if in_variadic && matches!(slot, Slot::Data | Slot::Struct) => {
                opaque.insert(at);
            }
            Arg::Call(o) if in_variadic => option(&o, at, &mut out, &mut field_slots, &mut opaque)?,
            Arg::Spread(b) if in_variadic => {
                let b = b?;
                let Value::Options(items) = &b.value else {
                    return Err(Gap::Other);
                };
                for o in items {
                    option(o, at, &mut out, &mut field_slots, &mut opaque)?;
                }
                built.extend(b.lines);
            }
            Arg::Name(b) if !in_variadic && slot == Slot::Struct => {
                let b = b?;
                let Value::Fields(fields) = &b.value else {
                    return Err(Gap::Other);
                };
                for f in fields {
                    field_slots.entry(f.clone()).or_default().insert(at);
                    out.insert(f.clone());
                }
                built.extend(b.lines);
            }
            _ if in_variadic => return Err(Gap::Other),
            _ if slot == Slot::Struct => return Err(Gap::Computed),
            _ => {
                opaque.insert(at);
            }
        }
    }
    if slots.is_none() && !literal {
        return Err(Gap::Other);
    }
    Ok(GoRead {
        options: out,
        field_slots,
        opaque,
        confidence,
        built,
        gap,
    })
}

/// The groups the facts give, by label: entry-point kinds per project and language, the overrides of each base, the
/// exports of a package by contract and the commands of a package bin (library), with what library saw but did not
/// group and what files in scope register, export or dispatch to outside it.
fn raw_groups(
    store: &Store,
    languages: &HashMap<String, String>,
    inputs: &Inputs,
) -> Result<(
    BTreeMap<String, BTreeSet<String>>,
    Vec<String>,
    library::Outside,
)> {
    let project = inputs.project;
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let language = |f: &str| languages.get(f).cloned().unwrap_or_default();
    let mut away: Vec<(String, EntryPointFact)> = Vec::new();
    for e in store.list_entry_points()? {
        let file = file_of(&e.symbol_id);
        let p = project(file);
        let label = format!(
            "{} handlers ({}{})",
            e.kind,
            language(file),
            if p.is_empty() {
                String::new()
            } else {
                format!(", project {p}")
            }
        );
        groups
            .entry(label.clone())
            .or_default()
            .insert(e.symbol_id.clone());
        if !(inputs.scope)(file) {
            away.push((label, e));
        }
    }
    for e in store.list_edges(Some("overrides"))? {
        groups
            .entry(format!("overrides of {}", display_target(&e.to_id)))
            .or_default()
            .insert(e.from_id.clone());
    }
    let (mut unbound, mut outside) = registered(store, languages, inputs, away)?;
    let (more, declared) = library::groups(store, languages, inputs, &mut groups)?;
    unbound.extend(more);
    outside.extend(declared);
    Ok((groups, unbound, outside))
}

/// What files in scope register although it is declared outside the scope (away: such entry points with the label of
/// their group): counted, not compared.
fn registered(
    store: &Store,
    languages: &HashMap<String, String>,
    inputs: &Inputs,
    away: Vec<(String, EntryPointFact)>,
) -> Result<(Vec<String>, library::Outside)> {
    let mut outside = library::Outside::new();
    if away.is_empty() {
        return Ok((Vec::new(), outside));
    }
    // an entry point names one file that registers it; the edges name each
    let mut by: HashMap<(String, String), Vec<String>> = HashMap::new();
    for kind in REGISTRATION_KINDS {
        for e in store.list_edges(Some(kind))? {
            by.entry((e.to_id, e.provenance.detail))
                .or_default()
                .push(e.provenance.file);
        }
    }
    let mut counted: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (label, e) in away {
        let edges = by.get(&(e.symbol_id.clone(), e.detail.clone()));
        for file in edges.into_iter().flatten().chain([&e.provenance.file]) {
            if (inputs.scope)(file)
                && let Some(l) = languages.get(file)
            {
                outside.insert((l.clone(), ENTRY_POINTS));
                counted
                    .entry(label.clone())
                    .or_default()
                    .insert(e.symbol_id.clone());
            }
        }
    }
    let omissions = counted
        .iter()
        .map(|(label, ids)| not_compared(label, ids.len()))
        .collect();
    Ok((omissions, outside))
}

fn not_compared(label: &str, n: usize) -> String {
    format!("{label}: {n} function(s) declared outside the scope: not compared")
}

/// a, b and c.
fn series(items: &[&str], and: &str) -> String {
    match items.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} {and} {last}", rest.join(", ")),
        _ => items.concat(),
    }
}

/// What one run reads once about Go callees: the ids of the project's struct types, and the slots of each callee.
#[derive(Default)]
struct GoCallees {
    ids: std::cell::OnceCell<HashSet<String>>,
    slots: std::cell::RefCell<HashMap<String, Option<Vec<(Slot, bool)>>>>,
    /// Whether each option function is seen to build its option.
    builds: std::cell::RefCell<HashMap<String, bool>>,
    types: std::cell::OnceCell<go_types::GoTypes>,
}

impl GoCallees {
    fn get(&self, store: &Store) -> Result<&HashSet<String>> {
        if let Some(ids) = self.ids.get() {
            return Ok(ids);
        }
        let ids = store
            .symbols()?
            .iter()
            .filter(|s| s.kind == "class" && s.signature.contains(" struct"))
            .map(|s| s.id.clone())
            .collect();
        Ok(self.ids.get_or_init(|| ids))
    }
}

fn member(
    graph: &CallGraph,
    store: &Store,
    source: &SourceView,
    structs: &GoCallees,
    language: &str,
    symbol: SymbolFact,
) -> Result<Member> {
    let mut calls: BTreeMap<String, CallInfo> = BTreeMap::new();
    // the lines that call each callee, with the id called there
    let mut lines: BTreeMap<String, BTreeMap<i64, String>> = BTreeMap::new();
    let mut unresolved: Vec<(i64, String)> = Vec::new();
    let edges = store.edges_from(&symbol.id, Some(&["calls", "instantiates"]))?;
    for e in &edges {
        if let Some(name) = e.to_id.strip_prefix("unresolved:") {
            unresolved.push((e.provenance.start_line, name.to_string()));
            continue;
        }
        let (line, conf) = (e.provenance.start_line, e.provenance.confidence);
        let target = display_target(&e.to_id);
        lines
            .entry(target.clone())
            .or_default()
            .insert(line, e.to_id.clone());
        let c = calls.entry(target).or_insert(CallInfo {
            line,
            text: None,
            confidence: conf,
            reads: vec![],
            guard: None,
        });
        c.line = c.line.min(line);
        c.confidence = c.confidence.min(conf);
    }
    let statements = source.has_statements(&symbol.file);
    // a Go function's calls are read from one parse of it, each by its line and callee name
    let wanted: Vec<(usize, &str)> = lines
        .values()
        .flatten()
        .map(|(line, id)| (*line as usize, callee_name(id)))
        .collect();
    let mut found_calls = if statements && !wanted.is_empty() {
        source.calls_on_lines(&symbol, &wanted)?
    } else {
        Vec::new()
    }
    .into_iter();
    let mut go_args = if statements && language == "go" {
        source
            .go_calls(&symbol, &wanted)?
            .unwrap_or_default()
            .into_iter()
    } else {
        Vec::new().into_iter()
    };
    // a name called on a line resolves to one target, never to several or none, that builds the option it gives
    let resolved = |name: &str, line: usize| -> std::result::Result<(String, f64), Gap> {
        let hits: BTreeMap<&str, f64> = edges
            .iter()
            .filter(|e| e.provenance.start_line == line as i64)
            .filter(|e| !e.to_id.starts_with("unresolved:") && callee_name(&e.to_id) == name)
            .map(|e| (e.to_id.as_str(), e.provenance.confidence))
            .collect();
        let (id, sure) = hits.first_key_value().ok_or(Gap::Unresolved)?;
        if hits.len() > 1 {
            return Err(Gap::Unresolved);
        }
        match builds_option(store, source, structs, id) {
            Ok(true) => Ok((id.to_string(), *sure)),
            _ => Err(Gap::Opaque),
        }
    };
    for (target, c) in calls.iter_mut().filter(|_| statements) {
        let mut guards: Vec<Option<Option<String>>> = Vec::new();
        for (line, id) in &lines[target] {
            let mut read = CallRead {
                line: *line,
                text: None,
                options: None,
                built: vec![],
                gap: None,
                field_slots: BTreeMap::new(),
                opaque: BTreeSet::new(),
                opaque_from: usize::MAX,
            };
            let args = go_args.next();
            let found = found_calls.next().unwrap_or_default();
            if found.is_empty() {
                guards.push(None);
                c.reads.push(read);
                continue;
            }
            if language == "go" {
                let callee = graph.symbol(id)?;
                let slots = match &callee {
                    Some(s) => go_slots(store, source, structs, s)?,
                    None => None,
                };
                match go_options(args.unwrap_or(Err(Gap::Other)), slots.as_deref(), &resolved) {
                    Ok(r) => {
                        read.options = Some(r.options);
                        read.built = r.built;
                        read.field_slots = r.field_slots;
                        read.opaque = r.opaque;
                        read.gap = r.gap;
                        c.confidence = c.confidence.min(r.confidence);
                    }
                    Err(gap) => read.gap = callee.is_some().then_some(gap),
                }
            } else if OPTION_LANGUAGES.contains(&language) {
                match (found.as_slice(), options_of(language, &found[0].0)) {
                    ([_], Some(r)) => {
                        read.options = Some(r.options);
                        read.field_slots = r.slots;
                        read.opaque = r.opaque;
                        read.opaque_from = r.opaque_from;
                    }
                    ([_], None) => read.gap = Some(Gap::Other),
                    _ => read.gap = Some(Gap::SameLine),
                }
            }
            guards.extend(found.iter().map(|(_, conditions)| {
                Some(
                    conditions
                        .iter()
                        .find(|x| matches!(x.kind, Reason::Guard | Reason::Control))
                        .map(|x| format!("{}:{} {}", symbol.file, x.start_line, x.text)),
                )
            }));
            read.text = found.into_iter().next().map(|(text, _)| text);
            c.reads.push(read);
        }
        let first = guards.first().cloned().flatten();
        c.guard = first.filter(|g| {
            guards
                .iter()
                .all(|x| x.as_ref().is_some_and(|x| x.is_some() == g.is_some()))
        });
        c.text = c.reads.first().and_then(|r| r.text.clone());
    }
    let mut effects: BTreeMap<String, f64> = BTreeMap::new();
    let mut reaches = BTreeSet::new();
    for r in graph.traverse(&symbol.id, Direction::Callees, EFFECT_DEPTH, None, false)? {
        if r.depth > 0 {
            reaches.insert(display_target(&r.id));
        }
        for e in graph.effects_of(&r.id)? {
            let c = r.confidence.min(e.provenance.confidence);
            effects
                .entry(e.kind.clone())
                .and_modify(|x| *x = x.max(c))
                .or_insert(c);
        }
    }
    unresolved.sort();
    unresolved.dedup();
    Ok(Member {
        target: display_target(&symbol.id),
        decorators: symbol.decorators.iter().map(|d| format!("@{d}")).collect(),
        symbol,
        calls,
        effects,
        reaches,
        unresolved,
        statements,
    })
}

fn first_three(mut v: Vec<String>) -> Vec<String> {
    skim_core::js::sort_strings(&mut v);
    v.truncate(3);
    v
}

/// Radar over the index: groups with their norms, candidates (strong first, deterministic order) and omissions.
pub fn radar(
    store: &Store,
    graph: &CallGraph,
    settings: &Radar,
    inputs: &Inputs,
) -> Result<RadarReport> {
    report(store, graph, settings, inputs, None)
}

/// Radar and the measured complexity, from one measurement of each file.
pub fn radar_with_complexity(
    store: &Store,
    graph: &CallGraph,
    settings: &Radar,
    inputs: &Inputs,
) -> Result<(RadarReport, ComplexityReport)> {
    let functions = Functions::read(store, inputs)?;
    Ok((
        report(store, graph, settings, inputs, Some(&functions))?,
        complexities(store, inputs, &functions)?,
    ))
}

fn report(
    store: &Store,
    graph: &CallGraph,
    settings: &Radar,
    inputs: &Inputs,
    functions: Option<&Functions>,
) -> Result<RadarReport> {
    let min_group = settings.min_group as usize;
    let expected: Vec<(JsRegex, JsRegex, &Expected)> = settings
        .expected
        .iter()
        .map(|x| {
            (
                JsRegex::new(&x.target, "").expect("validated regex"),
                JsRegex::new(&x.missing, "").expect("validated regex"),
                x,
            )
        })
        .collect();
    let files = store.list_files()?;
    let languages: HashMap<String, String> = files
        .iter()
        .map(|f| (f.path.clone(), f.language.clone()))
        .collect();
    let mut report = RadarReport::default();
    let mut generated_files: HashMap<String, bool> = HashMap::new();
    let mut peer_languages: BTreeSet<String> = BTreeSet::new();
    let (raw, unbound, outside) = raw_groups(store, &languages, inputs)?;
    report.omissions.extend(unbound);
    let structs = GoCallees::default();
    let symbols = store.symbols()?;
    let read;
    let functions = match (functions, inputs.member) {
        (Some(f), _) => f,
        (None, None) => {
            read = Functions::compared(store, inputs)?;
            &read
        }
        (None, Some(m)) => {
            let mut files = copies(store, inputs, m)?;
            files.extend(
                raw.values()
                    .filter(|ids| ids.contains(m))
                    .flatten()
                    .map(|id| file_of(id).to_string()),
            );
            read = Functions::read_only(store, inputs, |f| files.contains(f))?;
            &read
        }
    };
    for (label, ids) in raw {
        let ids: Vec<&String> = ids
            .iter()
            .filter(|id| (inputs.scope)(file_of(id)))
            .collect();
        if ids.is_empty()
            || inputs
                .member
                .is_some_and(|m| !ids.iter().any(|id| *id == m))
        {
            continue;
        }
        let mut excluded: Vec<(String, &'static str)> = Vec::new();
        let mut members: Vec<Member> = Vec::new();
        let mut voted: BTreeSet<String> = BTreeSet::new();
        for id in ids {
            let file = file_of(id);
            let language = languages.get(file).cloned().unwrap_or_default();
            peer_languages.insert(language.clone());
            let target = display_target(id);
            if let Some(why) = (inputs.is_test)(file) {
                excluded.push((target, why));
                continue;
            }
            let generated_file = *generated_files
                .entry(file.to_string())
                .or_insert_with(|| (inputs.read)(file).is_some_and(|t| generated(&t)));
            if generated_file {
                excluded.push((target, "generated file"));
                continue;
            }
            let Some(symbol) = graph.symbol(id)? else {
                continue;
            };
            match functions.body(&symbol) {
                Body::Is(b) if !voted.insert(b.to_string()) => {
                    excluded.push((target, "same body as another member"));
                    continue;
                }
                Body::Unread => {
                    excluded.push((target, "its text changed since it was indexed"));
                    continue;
                }
                Body::Without
                    if !symbol.body_hash.is_empty() && !voted.insert(symbol.body_hash.clone()) =>
                {
                    excluded.push((target, "same declaration as another member"));
                    continue;
                }
                _ => {}
            }
            members.push(member(
                graph,
                store,
                inputs.source,
                &structs,
                &language,
                symbol,
            )?);
        }
        let n = members.len();
        let lines = |m: &Member| (m.symbol.range.end_line - m.symbol.range.start_line + 1) as f64;
        let mut group = Group {
            label: label.clone(),
            n,
            members: members.iter().map(|m| m.target.clone()).collect(),
            excluded,
            norms: vec![],
            unresolved: members
                .iter()
                .filter(|m| !m.unresolved.is_empty())
                .map(|m| m.target.clone())
                .collect(),
            median_lines: median(members.iter().map(lines).collect()),
            median_callees: median(members.iter().map(|m| m.calls.len() as f64).collect()),
        };
        if n < min_group {
            report.omissions.push(format!(
                "{label}: {n} distinct member(s), fewer than {min_group}: no claim"
            ));
            report.groups.push(group);
            continue;
        }
        let without = members.iter().filter(|m| !m.statements).count();
        if without > 0 {
            report.omissions.push(format!(
                "{label}: options and guards not read for {without} member(s) (no statement analysis for their language)"
            ));
        }
        let language = members
            .first()
            .and_then(|m| languages.get(&m.symbol.file))
            .cloned()
            .unwrap_or_default();
        if !OPTION_LANGUAGES.contains(&language.as_str()) {
            report.omissions.push(format!(
                "{label}: call options are read for {} only",
                OPTION_LANGUAGES.join(", ")
            ));
        }
        let mut unknown: BTreeMap<Gap, usize> = BTreeMap::new();
        for m in &members {
            for (callee, c) in &m.calls {
                // a call not read, or read without telling whether it passes an option a peer passes
                let gap = c.reads.iter().find_map(|r| r.gap).or_else(|| {
                    members.iter().find_map(|o| {
                        let x = o.calls.get(callee)?;
                        x.options()
                            .find(|o| c.has_option(o, &x.slots_of(o)).is_none())
                            .and_then(|o| c.why_unread(o))
                    })
                });
                if let Some(gap) = gap {
                    *unknown.entry(gap).or_insert(0) += 1;
                }
            }
        }
        if !unknown.is_empty() {
            report.omissions.push(format!(
                "{label}: options of {} call(s) are unknown ({}): not compared",
                unknown.values().sum::<usize>(),
                unknown
                    .iter()
                    .map(|(gap, k)| format!("{k} {}", gap.describe()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        group.norms = compare(&label, &members, settings, &mut report.candidates);
        report.groups.push(group);
    }
    duplicates(
        &symbols,
        functions,
        inputs,
        &mut generated_files,
        &mut report,
    );
    for c in report.candidates.iter_mut() {
        if let Some((_, _, x)) = expected
            .iter()
            .find(|(t, m, _)| t.test(&c.target) && m.test(&c.subject))
        {
            c.expected = Some(x.note.clone());
        }
    }
    let mut unsupported: BTreeMap<String, usize> = BTreeMap::new();
    for f in &files {
        if (inputs.scope)(&f.path)
            && !peer_languages.contains(&f.language)
            && crate::lang::depth_of(&f.language) != "none"
        {
            *unsupported.entry(f.language.clone()).or_default() += 1;
        }
    }
    for (lang, count) in unsupported {
        let (outside, none): (Vec<&str>, Vec<&str>) = PEERS
            .iter()
            .partition(|p| outside.contains(&(lang.clone(), **p)));
        let outside = if outside.is_empty() {
            String::new()
        } else {
            format!(
                ", but {} declared outside the scope",
                series(&outside, "and")
            )
        };
        report.omissions.push(format!(
            "{lang}: {count} file(s), no {}{outside}: no peer group, no claim",
            series(&none, "or")
        ));
    }
    report.candidates.sort_by(|a, b| {
        (a.expected.is_some(), !a.strong)
            .cmp(&(b.expected.is_some(), !b.strong))
            .then_with(|| (b.support * a.of.max(1)).cmp(&(a.support * b.of.max(1))))
            .then_with(|| b.confidence.total_cmp(&a.confidence))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| skim_core::js::cmp_utf16(&a.group, &b.group))
            .then_with(|| skim_core::js::cmp_utf16(&a.target, &b.target))
            .then_with(|| skim_core::js::cmp_utf16(&a.subject, &b.subject))
    });
    Ok(report)
}

/// One measured function with what the indexed facts say of its place in the call graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    pub target: String,
    pub member: String,
    pub file: String,
    pub line: i64,
    pub lines: i64,
    pub metrics: Metrics,
    /// Distinct production symbols that call or instantiate it (itself excluded).
    pub callers: usize,
    /// Distinct test symbols that call it.
    pub test_callers: usize,
    /// Distinct symbols that register it as a handler (slice::graph::REGISTRATION_KINDS): references, not calls.
    pub registrations: usize,
    /// Distinct callees its calls resolve to, and distinct names it calls that skim could not resolve.
    pub callees: usize,
    pub unresolved: usize,
}

impl Measured {
    /// The conventions the function is at, as "cyclomatic 17 >= 15".
    pub fn over(&self) -> Vec<String> {
        let m = &self.metrics;
        [
            ("cyclomatic", m.cyclomatic, CYCLOMATIC_AT),
            ("cognitive", m.cognitive, COGNITIVE_AT),
            ("nesting", m.nesting, NESTING_AT),
        ]
        .iter()
        .filter(|(_, v, at)| v >= at)
        .map(|(k, v, at)| format!("{k} {v} >= {at}"))
        .collect()
    }
}

/// A file with the files that import it and the files it imports.
#[derive(Clone, Debug, PartialEq)]
pub struct Hub {
    pub file: String,
    /// Distinct production files importing it, and test files importing it.
    pub importers: usize,
    pub test_importers: usize,
    /// Distinct indexed files it imports.
    pub imports: usize,
}

/// Measured complexity over the scope (rules::metrics) with call-graph and import evidence from the indexed facts.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ComplexityReport {
    /// Production functions at a convention, most cognitive first.
    pub over: Vec<Measured>,
    /// Production functions with the most distinct production callers (at least two), most first.
    pub called: Vec<Measured>,
    /// Production files imported by the most production files (at least two), most first.
    pub hubs: Vec<Hub>,
    /// Functions measured, in production and in tests; test functions at a convention.
    pub measured: usize,
    pub measured_tests: usize,
    pub tests_over: usize,
    /// Function symbols in scope that have no number, never zero.
    pub unmeasured: Unmeasured,
    pub omissions: Vec<String>,
}

/// Why function symbols have no number.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Unmeasured {
    /// Declared without a body: interface, abstract, protocol members, prototypes, function heads.
    pub bodyless: usize,
    /// Their text has a syntax error.
    pub syntax_error: Vec<String>,
    /// The parse has no function where the symbol starts.
    pub unmatched: Vec<String>,
    /// By language without a measurer.
    pub no_measurer: BTreeMap<String, usize>,
}

/// Measures every function symbol in scope from one parse of each file's indexed text, and joins the call and
/// import facts: callers are distinct calling symbols (calls and instantiates edges, deduplicated, tests apart),
/// registrations are route and queue-consumer edges (slice::graph::REGISTRATION_KINDS), never counted as calls.
/// Generated files are not measured; a file whose text changed since it was indexed is not measured and is named in an
/// omission.
pub fn complexity(store: &Store, inputs: &Inputs) -> Result<ComplexityReport> {
    complexities(store, inputs, &Functions::read(store, inputs)?)
}

fn complexities(store: &Store, inputs: &Inputs, functions: &Functions) -> Result<ComplexityReport> {
    let files = store.files()?;
    let symbols = store.symbols()?;
    let mut by_file: BTreeMap<&str, Vec<&SymbolFact>> = BTreeMap::new();
    for s in symbols.iter() {
        by_file.entry(&s.file).or_default().push(s);
    }
    let mut report = ComplexityReport::default();
    let mut measured: Vec<(&SymbolFact, Metrics)> = Vec::new();
    let (mut generated_files, mut stale) = (0usize, Vec::new());
    for f in files.iter() {
        let Some(syms) = by_file.get(f.path.as_str()) else {
            continue;
        };
        let Some(read) = functions.0.get(&f.path) else {
            continue;
        };
        let Some(read) = read else {
            stale.push(f.path.clone());
            continue;
        };
        if read.generated {
            generated_files += 1;
            continue;
        }
        let Reading::Whole(m) = &read.measured else {
            let functions = syms
                .iter()
                .filter(|s| FUNCTION_KINDS.contains(&s.kind.as_str()))
                .count();
            *report
                .unmeasured
                .no_measurer
                .entry(f.language.clone())
                .or_default() += functions;
            continue;
        };
        let u = &mut report.unmeasured;
        u.bodyless += m.bodyless;
        u.syntax_error
            .extend(m.unparsed.iter().map(|id| display_target(id)));
        u.unmatched
            .extend(m.unmatched.iter().map(|id| display_target(id)));
        for s in syms {
            if let Some(x) = m.metrics.get(&s.id) {
                measured.push((s, *x));
            }
        }
    }
    if generated_files > 0 {
        report.omissions.push(format!(
            "complexity: {generated_files} generated file(s) not measured"
        ));
    }
    if !stale.is_empty() {
        report.omissions.push(format!(
            "complexity: {} file(s) not measured (unreadable or changed since indexed: run skim index): {}",
            stale.len(),
            listed(&stale)
        ));
    }
    let u = &report.unmeasured;
    if u.bodyless > 0 {
        report.omissions.push(format!(
            "complexity: {} function(s) declared without a body (interface, abstract, protocol or prototype): no number",
            u.bodyless
        ));
    }
    if !u.syntax_error.is_empty() {
        report.omissions.push(format!(
            "complexity: {} function(s) not measured (syntax error in their text): {}",
            u.syntax_error.len(),
            listed(&u.syntax_error)
        ));
    }
    if !u.unmatched.is_empty() {
        report.omissions.push(format!(
            "complexity: {} function symbol(s) not measured (the parse has no function where the symbol starts): {}",
            u.unmatched.len(),
            listed(&u.unmatched)
        ));
    }
    for (lang, n) in &u.no_measurer {
        report.omissions.push(format!(
            "complexity: {lang}: {n} function(s) not measured (no measurer for the language)"
        ));
    }
    let is_test = |file: &str| (inputs.is_test)(file).is_some();
    type Sets<'s> = (BTreeSet<&'s str>, BTreeSet<&'s str>);
    let mut callers: HashMap<&str, Sets> = HashMap::new();
    let mut callees: HashMap<&str, Sets> = HashMap::new();
    let mut registrations: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    let kinds: Vec<&str> = ["calls", "instantiates"]
        .into_iter()
        .chain(crate::slice::graph::REGISTRATION_KINDS.iter().copied())
        .collect();
    let links = store.call_links(&kinds)?;
    for (from, to, kind) in &links {
        if from == to {
            continue;
        }
        if crate::slice::graph::REGISTRATION_KINDS.contains(&kind.as_str()) {
            registrations.entry(to).or_default().insert(from);
            continue;
        }
        let out = callees.entry(from).or_default();
        match to.strip_prefix("unresolved:") {
            Some(name) => out.1.insert(name),
            None => out.0.insert(to),
        };
        let into = callers.entry(to).or_default();
        if is_test(file_of(from)) {
            into.1.insert(from);
        } else {
            into.0.insert(from);
        }
    }
    let empty: Sets = (BTreeSet::new(), BTreeSet::new());
    let mut production = Vec::new();
    for (s, metrics) in measured {
        let (ins, test_ins) = callers.get(s.id.as_str()).unwrap_or(&empty);
        let (outs, unresolved) = callees.get(s.id.as_str()).unwrap_or(&empty);
        let m = Measured {
            target: display_target(&s.id),
            member: s.id.clone(),
            file: s.file.clone(),
            line: s.range.start_line,
            lines: s.range.end_line - s.range.start_line + 1,
            metrics,
            callers: ins.len(),
            test_callers: test_ins.len(),
            registrations: registrations.get(s.id.as_str()).map_or(0, BTreeSet::len),
            callees: outs.len(),
            unresolved: unresolved.len(),
        };
        if is_test(&s.file) {
            report.measured_tests += 1;
            if !m.over().is_empty() {
                report.tests_over += 1;
            }
        } else {
            report.measured += 1;
            production.push(m);
        }
    }
    report.over = production
        .iter()
        .filter(|m| !m.over().is_empty())
        .cloned()
        .collect();
    report.over.sort_by(|a, b| {
        let key = |m: &Measured| (m.metrics.cognitive, m.metrics.cyclomatic, m.metrics.nesting);
        key(b)
            .cmp(&key(a))
            .then_with(|| skim_core::js::cmp_utf16(&a.target, &b.target))
    });
    report.called = production.into_iter().filter(|m| m.callers >= 2).collect();
    report.called.sort_by(|a, b| {
        b.callers
            .cmp(&a.callers)
            .then_with(|| skim_core::js::cmp_utf16(&a.target, &b.target))
    });
    let suffix = format!("#{}", skim_core::model::MODULE_NAME);
    let module = |id: &str| id.strip_suffix(suffix.as_str()).map(str::to_string);
    let indexed: BTreeSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let mut importers: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    let mut imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in store.import_facts()?.iter() {
        let (Some(from), Some(to)) = (module(&e.from_id), module(&e.to_id)) else {
            continue;
        };
        if from == to || !indexed.contains(to.as_str()) {
            continue;
        }
        imports.entry(from.clone()).or_default().insert(to.clone());
        let i = importers.entry(to).or_default();
        if is_test(&from) {
            i.1.insert(from);
        } else {
            i.0.insert(from);
        }
    }
    report.hubs = importers
        .into_iter()
        .filter(|(f, (p, _))| p.len() >= 2 && !is_test(f) && (inputs.scope)(f))
        .map(|(file, (p, t))| Hub {
            imports: imports.get(&file).map_or(0, BTreeSet::len),
            file,
            importers: p.len(),
            test_importers: t.len(),
        })
        .collect();
    report.hubs.sort_by(|a, b| {
        b.importers
            .cmp(&a.importers)
            .then_with(|| skim_core::js::cmp_utf16(&a.file, &b.file))
    });
    Ok(report)
}

/// A display list of at most ten targets, the rest counted.
fn listed(targets: &[String]) -> String {
    let mut s = targets
        .iter()
        .take(10)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if targets.len() > 10 {
        s.push_str(&format!(" and {} more", targets.len() - 10));
    }
    s
}

/// Functions with one body across the scope, whatever their names (metrics::bodies; no pairwise comparison): one
/// candidate per group of at least two functions outside generated files, its group naming where they are (production, production and
/// tests, tests only). Groups whose body is under MIN_DUPLICATE_LINES lines are counted in an omission, not listed. A
/// name like mock, fake or stub only annotates the group. With a member, only the group holding it.
fn duplicates(
    symbols: &[SymbolFact],
    functions: &Functions,
    inputs: &Inputs,
    generated_files: &mut HashMap<String, bool>,
    report: &mut RadarReport,
) {
    let wanted = match inputs.member {
        None => None,
        Some(m) => match symbols
            .iter()
            .find(|s| s.id == m)
            .map(|s| functions.body(s))
        {
            Some(Body::Is(b)) => Some(b),
            _ => return,
        },
    };
    let mut by_body: BTreeMap<&str, Vec<&SymbolFact>> = BTreeMap::new();
    let mut stale: BTreeSet<&str> = BTreeSet::new();
    for s in symbols {
        if !FUNCTION_KINDS.contains(&s.kind.as_str()) || !(inputs.scope)(&s.file) {
            continue;
        }
        // with a member only the files that may hold its body are read (copies)
        if inputs.member.is_some() && !functions.0.contains_key(&s.file) {
            continue;
        }
        match functions.body(s) {
            Body::Is(b) if wanted.is_none_or(|w| w == b) => {
                by_body.entry(b).or_default().push(s);
            }
            Body::Unread => {
                stale.insert(&s.file);
            }
            _ => {}
        }
    }
    if !stale.is_empty() {
        report.omissions.push(format!(
            "duplicates: {} file(s) not compared (unreadable or changed since indexed)",
            stale.len()
        ));
    }
    let (mut small, mut generated_members) = (0usize, 0usize);
    let double = skim_core::re!("mock|fake|stub", "i");
    for (_, mut group) in by_body {
        if group.len() < 2 {
            continue;
        }
        let before = group.len();
        group.retain(|s| {
            !*generated_files
                .entry(s.file.clone())
                .or_insert_with(|| (inputs.read)(&s.file).is_some_and(|t| generated(&t)))
        });
        generated_members += before - group.len();
        if group.len() < 2 {
            continue;
        }
        let lines = group[0].range.end_line - group[0].range.start_line + 1;
        if lines < MIN_DUPLICATE_LINES {
            small += 1;
            continue;
        }
        group.sort_by(|a, b| skim_core::js::cmp_utf16(&a.id, &b.id));
        let tests = group
            .iter()
            .filter(|s| (inputs.is_test)(&s.file).is_some())
            .count();
        let class = match tests {
            0 => "production",
            t if t == group.len() => "tests only",
            _ => "production and tests",
        };
        let targets: Vec<String> = group.iter().map(|s| display_target(&s.id)).collect();
        // with a member, the claim is about it
        let lead = group
            .iter()
            .position(|s| Some(s.id.as_str()) == inputs.member)
            .unwrap_or(0);
        let mut uncertainty = vec![
            "identical bodies may be intended (adapters, implementations of one interface)".into(),
        ];
        let doubles: Vec<&str> = targets
            .iter()
            .filter(|t| double.test(t))
            .map(String::as_str)
            .collect();
        if !doubles.is_empty() {
            uncertainty.push(format!("named as test doubles: {}", doubles.join(", ")));
        }
        report.candidates.push(Candidate {
            kind: Kind::Duplicate,
            group: class.into(),
            target: targets[lead].clone(),
            member: group[lead].id.clone(),
            subject: format!(
                "one body ({lines} lines) in {} functions: {}",
                group.len(),
                listed(&targets)
            ),
            support: group.len(),
            of: group.len(),
            counterexamples: vec![],
            confidence: 1.0,
            strong: false,
            uncertainty,
            status: Support::Partial,
            evidence: group
                .iter()
                .take(10)
                .map(|s| format!("{}:{} {}", s.file, s.range.start_line, s.signature))
                .collect(),
            expected: None,
        });
    }
    if small > 0 {
        report.omissions.push(format!(
            "duplicates: {small} group(s) of identical bodies under {MIN_DUPLICATE_LINES} lines counted, not listed"
        ));
    }
    if generated_members > 0 {
        report.omissions.push(format!(
            "duplicates: {generated_members} function(s) in generated files not compared"
        ));
    }
}

/// The body of a function, as metrics::bodies compares it.
enum Body<'f> {
    Is(&'f str),
    /// One no other function has.
    Own,
    /// Declared without one.
    Without,
    /// The file's text is not the one the index holds.
    Unread,
}

/// The functions of one file, from its indexed text.
struct FileFunctions {
    generated: bool,
    measured: Reading,
}

enum Reading {
    /// No measurer for the language.
    No,
    Whole(Measurement),
    /// The bodies, by symbol id, of the functions another may share; every other function has one of its own.
    Shared(HashMap<String, String>),
}

/// The functions of the files read that have some, measured once; None for a file whose text is not the indexed
/// one.
struct Functions(HashMap<String, Option<FileFunctions>>);

/// The files that may hold a copy of a function's body, its own included, told from their text without parsing them.
fn copies(store: &Store, inputs: &Inputs, id: &str) -> Result<HashSet<String>> {
    let symbols = store.symbols()?;
    let mut by_file: BTreeMap<&str, Vec<&SymbolFact>> = BTreeMap::new();
    for s in symbols
        .iter()
        .filter(|s| FUNCTION_KINDS.contains(&s.kind.as_str()) && (inputs.scope)(&s.file))
    {
        by_file.entry(&s.file).or_default().push(s);
    }
    let Some(of) = symbols.iter().find(|s| s.id == id) else {
        return Ok(HashSet::new());
    };
    let language = store.get_file(&of.file)?.map(|f| f.language);
    let tokens = match (language, by_file.get(of.file.as_str())) {
        (Some(l), Some(all)) => {
            (inputs.read)(&of.file).and_then(|text| body_tokens(&l, &text, all, of))
        }
        _ => None,
    };
    let mut out = HashSet::from([of.file.clone()]);
    let mut texts: Vec<(&str, Vec<&SymbolFact>, String)> = Vec::new();
    for (file, all) in by_file {
        if all
            .iter()
            .any(|s| !s.body_hash.is_empty() && s.body_hash == of.body_hash)
        {
            out.insert(file.to_string());
        } else if tokens.is_some()
            && let Some(text) = (inputs.read)(file)
        {
            texts.push((file, all, text));
        }
    }
    let tokens = tokens.unwrap_or_default();
    let holds = crate::par::map(&texts, |(file, all, text)| {
        let starts = line_starts(crate::lang::language_of(file), text);
        all.iter().any(|s| {
            let from = starts.get((s.range.start_line - 1).max(0) as usize);
            let to = starts
                .get(s.range.end_line as usize)
                .copied()
                .unwrap_or(text.len());
            from.is_some_and(|from| may_hold(&text[*from..to], &tokens))
        })
    });
    out.extend(
        texts
            .iter()
            .zip(holds)
            .filter(|(_, holds)| *holds)
            .map(|((file, ..), _)| file.to_string()),
    );
    Ok(out)
}

/// Files whose text and parse are held at once: one per worker of par::map, as more only costs memory.
const BATCH: usize = 8;

impl Functions {
    /// Which functions have one body, for a report that needs no other measure of them. A function is parsed only when
    /// its text does not rule out that another has its body (metrics::extents), or when its declaration equals another
    /// symbol's, which decides where no body is found (body).
    fn compared(store: &Store, inputs: &Inputs) -> Result<Functions> {
        let (files, symbols) = (store.files()?, store.symbols()?);
        let mut by_file: HashMap<&str, Vec<&SymbolFact>> = HashMap::new();
        let mut declared: HashMap<&str, usize> = HashMap::new();
        for s in symbols.iter() {
            *declared.entry(&s.body_hash).or_default() += 1;
            if FUNCTION_KINDS.contains(&s.kind.as_str()) {
                by_file.entry(&s.file).or_default().push(s);
            }
        }
        let texts: Vec<(&FileFact, &Vec<&SymbolFact>, Option<String>)> = files
            .iter()
            .filter(|f| (inputs.scope)(&f.path))
            .filter_map(|f| Some((f, by_file.get(f.path.as_str())?, (inputs.read)(&f.path))))
            .collect();
        let each: Vec<&(&FileFact, &Vec<&SymbolFact>, Option<String>)> = texts.iter().collect();
        let told = crate::par::map(&each, |&(f, functions, text)| {
            let text = text
                .as_ref()
                .filter(|t| skim_core::model::sha256(t) == f.content_hash)?;
            Some((text, extents(&f.language, text, functions)))
        });
        let mut out = HashMap::new();
        let mut all: Vec<Extent> = Vec::new();
        let mut own: Vec<(&FileFact, &SymbolFact, &str)> = Vec::new();
        let mut whole: Vec<(&FileFact, &Vec<&SymbolFact>, &String)> = Vec::new();
        for ((f, functions, _), told) in texts.iter().zip(told) {
            match told {
                None => {
                    out.insert(f.path.clone(), None);
                }
                Some((text, None)) => whole.push((f, functions, text)),
                Some((text, Some(extents))) => {
                    let read = FileFunctions {
                        generated: generated(text),
                        measured: Reading::Shared(HashMap::new()),
                    };
                    out.insert(f.path.clone(), Some(read));
                    for (s, (text, extent)) in functions.iter().zip(extents) {
                        own.push((f, s, text));
                        all.push(extent);
                    }
                }
            }
        }
        let mut parse = |whole: &[(&FileFact, &Vec<&SymbolFact>, &String)]| {
            let mut extents = Vec::new();
            for batch in whole.chunks(BATCH) {
                let read = crate::par::map(batch, |(f, functions, text)| {
                    measure_extents(&f.language, &f.path, text, functions)
                });
                for ((f, _, text), read) in batch.iter().zip(read) {
                    let measured = read.map_or(Reading::No, |(m, more)| {
                        extents.extend(more);
                        Reading::Whole(m)
                    });
                    let generated = generated(text);
                    out.insert(
                        f.path.clone(),
                        Some(FileFunctions {
                            generated,
                            measured,
                        }),
                    );
                }
            }
            extents
        };
        all.extend(parse(&whole));
        let shared = shared(&all);
        let wanted: Vec<&(&FileFact, &SymbolFact, &str)> = own
            .iter()
            .zip(shared)
            .filter(|((_, s, _), shared)| {
                *shared || (!s.body_hash.is_empty() && declared[s.body_hash.as_str()] > 1)
            })
            .map(|(x, _)| x)
            .collect();
        // a function is parsed apart from its file only where that reads much less than the file
        const APART: usize = 8;
        let mut length: HashMap<&str, usize> = HashMap::new();
        for (f, _, text) in &wanted {
            *length.entry(&f.path).or_default() += text.len();
        }
        let mut again: BTreeSet<&str> = texts
            .iter()
            .filter_map(|(f, _, text)| Some((f.path.as_str(), text.as_ref()?.len())))
            .filter(|(f, all)| length.get(f).is_some_and(|n| n * APART > *all))
            .map(|(f, _)| f)
            .collect();
        let mut alone: Vec<(&SymbolFact, String)> = Vec::new();
        for (f, s, text) in wanted {
            if again.contains(f.path.as_str()) {
                continue;
            }
            let script = crate::lang::is_typescript_family(Some(&f.language));
            match script.then(|| body_alone(s, text)).flatten() {
                Some(body) => alone.push((s, body)),
                None => {
                    again.insert(&f.path);
                }
            }
        }
        let whole: Vec<(&FileFact, &Vec<&SymbolFact>, &String)> = texts
            .iter()
            .filter(|(f, ..)| again.contains(f.path.as_str()))
            .filter_map(|(f, functions, text)| Some((*f, *functions, text.as_ref()?)))
            .collect();
        parse(&whole);
        for (s, body) in alone {
            if let Some(Some(FileFunctions {
                measured: Reading::Shared(bodies),
                ..
            })) = out.get_mut(&s.file)
            {
                bodies.insert(s.id.clone(), body);
            }
        }
        Ok(Functions(out))
    }

    fn read(store: &Store, inputs: &Inputs) -> Result<Functions> {
        Functions::read_only(store, inputs, |_| true)
    }

    fn read_only(
        store: &Store,
        inputs: &Inputs,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<Functions> {
        let (files, symbols) = (store.files()?, store.symbols()?);
        let mut by_file: HashMap<&str, Vec<&SymbolFact>> = HashMap::new();
        for s in symbols.iter() {
            by_file.entry(&s.file).or_default().push(s);
        }
        let wanted: Vec<&FileFact> = files
            .iter()
            .filter(|f| {
                (inputs.scope)(&f.path)
                    && wanted(&f.path)
                    && by_file.get(f.path.as_str()).is_some_and(|syms| {
                        syms.iter()
                            .any(|s| FUNCTION_KINDS.contains(&s.kind.as_str()))
                    })
            })
            .collect();
        let mut out = HashMap::new();
        for batch in wanted.chunks(BATCH) {
            let texts: Vec<(&FileFact, Option<String>)> =
                batch.iter().map(|f| (*f, (inputs.read)(&f.path))).collect();
            let read = crate::par::map(&texts, |(f, text)| {
                let text = text
                    .as_ref()
                    .filter(|t| skim_core::model::sha256(t) == f.content_hash)?;
                Some(FileFunctions {
                    generated: generated(text),
                    measured: measure(&f.language, &f.path, text, &by_file[f.path.as_str()])
                        .map_or(Reading::No, Reading::Whole),
                })
            });
            out.extend(texts.iter().map(|(f, _)| f.path.clone()).zip(read));
        }
        Ok(Functions(out))
    }

    fn body<'f>(&'f self, s: &'f SymbolFact) -> Body<'f> {
        // where no function was found only an equal declaration, name included, is known to be the same
        let declared = || {
            if s.body_hash.is_empty() {
                Body::Without
            } else {
                Body::Is(&s.body_hash)
            }
        };
        if !FUNCTION_KINDS.contains(&s.kind.as_str()) {
            return declared();
        }
        match self.0.get(&s.file) {
            None | Some(None) => Body::Unread,
            Some(Some(f)) => match &f.measured {
                Reading::No => declared(),
                Reading::Shared(bodies) => bodies.get(&s.id).map_or(Body::Own, |b| Body::Is(b)),
                Reading::Whole(m) => match m.bodies.get(&s.id) {
                    Some(b) => Body::Is(b),
                    None if m.unmatched.contains(&s.id) => declared(),
                    None => Body::Without,
                },
            },
        }
    }
}

/// The norms of one group of at least minGroup distinct members, and the candidates that break them.
fn compare(
    label: &str,
    members: &[Member],
    settings: &Radar,
    out: &mut Vec<Candidate>,
) -> Vec<Norm> {
    let support = settings.support;
    let min_peers = (settings.min_group as usize).saturating_sub(1).max(1);
    // agreement among the other members only: a member is never evidence about itself
    let needed = |others: usize| ((support * others as f64).ceil() as usize).max(1);
    let n = members.len();
    let mut norms = Vec::new();
    let claim = |kind: Kind, m: &Member, subject: String, support: usize, of: usize| Candidate {
        kind,
        group: label.to_string(),
        target: m.target.clone(),
        member: m.symbol.id.clone(),
        subject,
        support,
        of,
        counterexamples: vec![],
        confidence: 1.0,
        strong: false,
        uncertainty: vec![],
        status: Support::Supported,
        evidence: vec![],
        expected: None,
    };
    let finish = |mut c: Candidate, m: &Member, missing: bool| -> Candidate {
        if !c.uncertainty.is_empty() {
            c.status = Support::Partial;
        }
        if missing && !m.unresolved.is_empty() {
            c.uncertainty
                .push("the member has unresolved calls, which may reach it".into());
            c.status = Support::Inconclusive;
        }
        if c.confidence < STRONG_CONFIDENCE {
            c.uncertainty.push(format!(
                "the calls are resolved at confidence {}",
                skim_core::js::to_fixed(c.confidence, 2)
            ));
        }
        c.strong = c.kind.can_be_strong() && c.uncertainty.is_empty();
        c
    };
    let all_calls: BTreeSet<&String> = members.iter().flat_map(|m| m.calls.keys()).collect();
    let all_decorators: BTreeSet<&String> = members.iter().flat_map(|m| &m.decorators).collect();
    // group norms, counted over all members
    let count = |f: &dyn Fn(&Member) -> bool| members.iter().filter(|m| f(m)).count();
    for c in &all_calls {
        let lead = count(&|m| m.leading().contains(c));
        if lead >= needed(n) {
            norms.push(Norm {
                kind: "leading",
                subject: (*c).clone(),
                support: lead,
                of: n,
            });
        }
        let have = count(&|m| m.calls.contains_key(*c));
        if have >= needed(n) {
            norms.push(Norm {
                kind: "call",
                subject: (*c).clone(),
                support: have,
                of: n,
            });
        }
    }
    for d in &all_decorators {
        let have = count(&|m| m.decorators.contains(*d));
        if have >= needed(n) {
            norms.push(Norm {
                kind: "call",
                subject: (*d).clone(),
                support: have,
                of: n,
            });
        }
    }
    for m in members {
        let others: Vec<&Member> = members
            .iter()
            .filter(|o| o.symbol.id != m.symbol.id)
            .collect();
        let mine = m.leading();
        let mut leading_claimed: BTreeSet<&String> = BTreeSet::new();
        // the call the peers lead with
        for c in &all_calls {
            if mine.contains(c) {
                continue;
            }
            let lead: Vec<&Member> = others
                .iter()
                .copied()
                .filter(|o| o.leading().contains(c))
                .collect();
            if lead.len() < needed(others.len()) {
                continue;
            }
            leading_claimed.insert(c);
            let has = m.calls.contains_key(*c);
            let kind = if has {
                Kind::LateLeading
            } else {
                Kind::MissingLeading
            };
            let mut x = claim(kind, m, (*c).clone(), lead.len(), others.len());
            x.confidence = lead
                .iter()
                .map(|o| o.calls[*c].confidence)
                .fold(1.0, f64::min);
            if has {
                x.confidence = x.confidence.min(m.calls[*c].confidence);
                let before = mine
                    .iter()
                    .next()
                    .map(|f| m.call_line(f))
                    .unwrap_or_default();
                x.evidence = vec![
                    format!("first: {before}"),
                    format!("then: {}", m.call_line(c)),
                ];
            }
            x.evidence.push(format!("peer: {}", lead[0].call_line(c)));
            x.counterexamples = first_three(
                others
                    .iter()
                    .filter(|o| !o.leading().contains(c))
                    .map(|o| o.target.clone())
                    .collect(),
            );
            out.push(finish(x, m, !has));
        }
        // other calls and decorators most peers make
        for f in all_calls.iter().chain(all_decorators.iter()) {
            if m.calls.contains_key(*f) || m.decorators.contains(*f) || leading_claimed.contains(f)
            {
                continue;
            }
            let have: Vec<&Member> = others
                .iter()
                .copied()
                .filter(|o| o.calls.contains_key(*f) || o.decorators.contains(*f))
                .collect();
            if have.len() < needed(others.len()) {
                continue;
            }
            let mut x = claim(Kind::MissingCall, m, (*f).clone(), have.len(), others.len());
            x.confidence = have
                .iter()
                .map(|o| o.calls.get(*f).map_or(1.0, |c| c.confidence))
                .fold(1.0, f64::min);
            x.counterexamples = first_three(
                others
                    .iter()
                    .filter(|o| !o.calls.contains_key(*f) && !o.decorators.contains(*f))
                    .map(|o| o.target.clone())
                    .collect(),
            );
            if let Some(o) = have.iter().find(|o| o.calls.contains_key(*f)) {
                x.evidence.push(format!("peer: {}", o.call_line(f)));
            }
            out.push(finish(x, m, true));
        }
        // options and guards of the calls the member shares with its peers
        for (c, info) in &m.calls {
            {
                let seen = || {
                    members
                        .iter()
                        .filter_map(|o| o.calls.get(c))
                        .flat_map(CallInfo::options)
                };
                let union: BTreeSet<&String> = others
                    .iter()
                    .filter_map(|o| o.calls.get(c))
                    .flat_map(CallInfo::options)
                    .collect();
                for opt in union {
                    let written = written_in(members, c, opt);
                    if info.has_option(opt, &written) != Some(false) {
                        continue;
                    }
                    let read: Vec<&Member> = others
                        .iter()
                        .copied()
                        .filter(|o| {
                            o.calls
                                .get(c)
                                .is_some_and(|x| x.has_option(opt, &written).is_some())
                        })
                        .collect();
                    if read.len() < min_peers {
                        continue;
                    }
                    let pass: Vec<&Member> = read
                        .iter()
                        .copied()
                        .filter(|o| o.calls[c].has_option(opt, &written) == Some(true))
                        .collect();
                    if pass.len() < needed(read.len()) {
                        continue;
                    }
                    let mut x = claim(
                        Kind::CallOption,
                        m,
                        format!("{c} without {}", option_name(opt, seen())),
                        pass.len(),
                        read.len(),
                    );
                    x.confidence = pass
                        .iter()
                        .map(|o| o.calls[c].confidence)
                        .fold(info.confidence, f64::min);
                    x.evidence = m.option_lines(c).concat();
                    x.evidence.extend(
                        pass[0]
                            .option_lines(c)
                            .swap_remove(0)
                            .into_iter()
                            .map(|l| format!("peer: {l}")),
                    );
                    x.counterexamples = first_three(
                        read.iter()
                            .filter(|o| o.calls[c].has_option(opt, &written) == Some(false))
                            .map(|o| o.target.clone())
                            .collect(),
                    );
                    out.push(finish(x, m, false));
                }
            }
            if info.guard == Some(None) {
                let read: Vec<&Member> = others
                    .iter()
                    .copied()
                    .filter(|o| o.calls.get(c).is_some_and(|x| x.guard.is_some()))
                    .collect();
                let guarded: Vec<&Member> = read
                    .iter()
                    .copied()
                    .filter(|o| matches!(o.calls[c].guard, Some(Some(_))))
                    .collect();
                if read.len() < min_peers || guarded.len() < needed(read.len()) {
                    continue;
                }
                let mut x = claim(
                    Kind::Guard,
                    m,
                    format!("{c} without a guard"),
                    guarded.len(),
                    read.len(),
                );
                x.confidence = guarded
                    .iter()
                    .map(|o| o.calls[c].confidence)
                    .fold(info.confidence, f64::min);
                let peer = guarded[0];
                x.evidence = vec![
                    m.call_line(c),
                    format!(
                        "peer: {} after {}",
                        peer.call_line(c),
                        peer.calls[c].guard.clone().flatten().unwrap_or_default()
                    ),
                ];
                x.counterexamples = first_three(
                    read.iter()
                        .filter(|o| o.calls[c].guard == Some(None))
                        .map(|o| o.target.clone())
                        .collect(),
                );
                out.push(finish(x, m, false));
            }
        }
        for (kind, conf) in &m.effects {
            let reach = others
                .iter()
                .filter(|o| o.effects.contains_key(kind))
                .count();
            if others.len() - reach < needed(others.len()) {
                continue;
            }
            let mut x = claim(
                Kind::ExtraEffect,
                m,
                kind.clone(),
                others.len() - reach,
                others.len(),
            );
            x.confidence = *conf;
            x.counterexamples = first_three(
                others
                    .iter()
                    .filter(|o| o.effects.contains_key(kind))
                    .map(|o| o.target.clone())
                    .collect(),
            );
            x.uncertainty
                .push("the effect may be what sets the member apart by design".into());
            out.push(finish(x, m, false));
        }
    }
    // options and guards as group norms
    for c in &all_calls {
        let opts: BTreeSet<&String> = members
            .iter()
            .filter_map(|m| m.calls.get(*c))
            .flat_map(CallInfo::options)
            .collect();
        for o in &opts {
            let written = written_in(members, c, o);
            let read: Vec<&Member> = members
                .iter()
                .filter(|m| {
                    m.calls
                        .get(*c)
                        .is_some_and(|x| x.has_option(o, &written).is_some())
                })
                .collect();
            let k = read
                .iter()
                .filter(|m| m.calls[*c].has_option(o, &written) == Some(true))
                .count();
            if read.len() > min_peers && k >= needed(read.len()) {
                norms.push(Norm {
                    kind: "option",
                    subject: format!("{c} with {}", option_name(o, opts.iter().copied())),
                    support: k,
                    of: read.len(),
                });
            }
        }
        let read: Vec<&Member> = members
            .iter()
            .filter(|m| m.calls.get(*c).is_some_and(|x| x.guard.is_some()))
            .collect();
        let k = read
            .iter()
            .filter(|m| matches!(m.calls[*c].guard, Some(Some(_))))
            .count();
        if read.len() > min_peers && k >= needed(read.len()) {
            norms.push(Norm {
                kind: "guard",
                subject: format!("{c} after a guard"),
                support: k,
                of: read.len(),
            });
        }
    }
    let lines = |m: &Member| m.symbol.range.end_line - m.symbol.range.start_line + 1;
    let median_lines = median(members.iter().map(|m| lines(m) as f64).collect());
    let median_callees = median(members.iter().map(|m| m.calls.len() as f64).collect());
    for m in members {
        let mut why = Vec::new();
        if lines(m) >= MIN_LINES && lines(m) as f64 >= COMPLEXITY_FACTOR * median_lines {
            why.push(format!("{} lines vs median {median_lines}", lines(m)));
        }
        if m.calls.len() >= MIN_CALLEES
            && m.calls.len() as f64 >= COMPLEXITY_FACTOR * median_callees
        {
            why.push(format!(
                "{} callees vs median {median_callees}",
                m.calls.len()
            ));
        }
        if why.is_empty() {
            continue;
        }
        let mut x = claim(Kind::Complexity, m, why.join(", "), n - 1, n - 1);
        x.uncertainty
            .push("size alone does not make the member wrong".into());
        x.status = Support::Partial;
        out.push(x);
    }
    norms
}

// ---------------------------------------------------------------- sibling propagation

/// A verified property of an exemplar a sibling may lack.
#[derive(Clone, Debug, PartialEq)]
pub enum Property {
    /// It calls the callee.
    Call(String),
    /// Its first call (lowest line) is to the callee.
    Leading(String),
    /// A condition decides whether its call to the callee runs (the condition, as file:line text).
    Guard(String, String),
    /// It passes the option to the callee (a functional option by the id of its function).
    Option(String, String),
    /// It is wrapped by a decorator the project defines.
    Wrapper(String),
    /// It reaches the effect kind within EFFECT_DEPTH calls, at the confidence of the facts.
    Effect(String, f64),
}

impl Property {
    pub fn kind(&self) -> &'static str {
        match self {
            Property::Call(_) => "call",
            Property::Leading(_) => "leading",
            Property::Guard(..) => "guard",
            Property::Option(..) => "option",
            Property::Wrapper(_) => "wrapper",
            Property::Effect(..) => "effect",
        }
    }

    pub fn subject(&self) -> String {
        match self {
            Property::Call(c) => c.clone(),
            Property::Leading(c) => format!("{c} first"),
            Property::Guard(c, _) => format!("{c} after a guard"),
            Property::Option(c, o) => format!("{c} with {}", callee_name(o)),
            Property::Wrapper(d) => format!("@{d}"),
            Property::Effect(k, _) => k.clone(),
        }
    }

    /// The callee the property is about, when it is about a call.
    fn callee(&self) -> Option<&str> {
        match self {
            Property::Call(c) | Property::Leading(c) | Property::Guard(c, _) => Some(c),
            Property::Option(c, _) => Some(c),
            _ => None,
        }
    }
}

/// How a sibling breaks one property of the exemplar.
#[derive(Clone, Debug, PartialEq)]
pub struct Divergence {
    /// Index of the property in SiblingReport::properties.
    pub property: usize,
    /// missing-call, late-call, unguarded-call, missing-option, missing-wrapper, missing-effect
    pub kind: &'static str,
    pub subject: String,
    /// Lowest provenance confidence of the facts it rests on.
    pub confidence: f64,
    pub status: Support,
    pub uncertainty: Vec<String>,
    /// The sibling's and the exemplar's lines it rests on (file:line text).
    pub evidence: Vec<String>,
    /// Lines of the sibling it points at.
    pub lines: Vec<i64>,
}

/// One structurally related peer of the exemplar and how it differs.
#[derive(Clone, Debug, PartialEq)]
pub struct Sibling {
    pub symbol: SymbolFact,
    pub target: String,
    /// The relations that make it a sibling.
    pub relations: Vec<String>,
    pub divergences: Vec<Divergence>,
    /// Properties whose facts were not read for it: not compared.
    pub unread: Vec<String>,
    /// Calls skim could not resolve: (line, name).
    pub unresolved: Vec<(i64, String)>,
}

impl Sibling {
    /// The least settled status of its divergences.
    pub fn status(&self) -> Option<Support> {
        self.divergences
            .iter()
            .map(|d| d.status)
            .max_by_key(|s| unsettled(*s))
    }
}

fn unsettled(s: Support) -> u8 {
    match s {
        Support::Supported => 0,
        Support::Partial => 1,
        Support::Inconclusive => 2,
        Support::Contradicted => 3,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SiblingReport {
    pub exemplar: SymbolFact,
    pub properties: Vec<Property>,
    /// (property, file:line text it rests on in the exemplar)
    pub property_lines: Vec<Option<(i64, String)>>,
    /// Siblings compared that have each property.
    pub shared: Vec<usize>,
    /// Each relation with the siblings it gives (before exclusions).
    pub relations: Vec<(String, usize)>,
    /// Every sibling compared, in target order.
    pub siblings: Vec<Sibling>,
    pub excluded: Vec<(String, &'static str)>,
    pub omissions: Vec<String>,
}

/// A decorator a project symbol defines (its name, or qualified name, is the decorator without arguments).
fn project_wrapper(decorator: &str, symbols: &[SymbolFact]) -> bool {
    let name = decorator.split('(').next().unwrap_or(decorator).trim();
    symbols
        .iter()
        .any(|s| s.kind != "module" && (s.name == name || s.id.rsplit('#').next() == Some(name)))
}

/// Sibling propagation: the peers the facts relate to an exemplar a user confirmed (the handlers of its entry-point
/// group, the overrides of its base method, the symbols wrapped by the same project decorator) compared with its
/// verified properties: calls, the call it leads with, the guards and options of its calls, its project wrappers and
/// the effects it reaches. Each divergence is a hypothesis with its support status: inconclusive when an unresolved
/// call of the sibling may hide what it lacks, partial when the facts it rests on are uncertain; properties whose facts
/// were not read for a sibling are not compared and say so. Never a finding: check, its gates and exit codes do not
/// use it.
pub fn siblings(
    store: &Store,
    graph: &CallGraph,
    inputs: &Inputs,
    exemplar: SymbolFact,
) -> Result<SiblingReport> {
    let files = store.list_files()?;
    let languages: HashMap<String, String> = files
        .iter()
        .map(|f| (f.path.clone(), f.language.clone()))
        .collect();
    let language = |f: &str| languages.get(f).cloned().unwrap_or_default();
    let mut related: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut relations: Vec<(String, usize)> = Vec::new();
    for (label, ids) in raw_groups(store, &languages, inputs)?.0 {
        if !ids.contains(&exemplar.id) {
            continue;
        }
        let others: Vec<&String> = ids.iter().filter(|id| **id != exemplar.id).collect();
        for id in &others {
            related
                .entry((*id).clone())
                .or_default()
                .push(label.clone());
        }
        relations.push((label, others.len()));
    }
    let symbols = store.symbols()?;
    let wrappers: Vec<&String> = exemplar
        .decorators
        .iter()
        .filter(|d| project_wrapper(d, &symbols))
        .collect();
    for d in &wrappers {
        let label = format!("wrapped by @{d}");
        let others: Vec<&SymbolFact> = symbols
            .iter()
            .filter(|s| s.id != exemplar.id && s.decorators.contains(d))
            .collect();
        for s in &others {
            related.entry(s.id.clone()).or_default().push(label.clone());
        }
        relations.push((label, others.len()));
    }
    let structs = GoCallees::default();
    let e = member(
        graph,
        store,
        inputs.source,
        &structs,
        &language(&exemplar.file),
        exemplar.clone(),
    )?;
    let mut omissions = Vec::new();
    if relations.is_empty() {
        omissions.push(format!(
            "{}: in no peer group (entry points, overrides, package exports, bin commands) and no project wrapper: no sibling",
            e.target
        ));
    }
    if !e.statements {
        omissions.push(format!(
            "{}: no statement analysis for its language: its guards and options are not propagated",
            e.target
        ));
    }
    if !e.unresolved.is_empty() {
        omissions.push(format!(
            "{}: unresolved calls ({}): what they reach is not propagated",
            e.target,
            e.unresolved
                .iter()
                .map(|(l, n)| format!("{n} at line {l}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut properties = Vec::new();
    let mut property_lines = Vec::new();
    let leading = e.leading();
    for (c, info) in &e.calls {
        let at = Some((info.line, e.call_line(c)));
        properties.push(Property::Call(c.clone()));
        property_lines.push(at.clone());
        if leading.contains(c) && e.calls.len() > 1 {
            properties.push(Property::Leading(c.clone()));
            property_lines.push(at.clone());
        }
        if let Some(Some(g)) = &info.guard {
            properties.push(Property::Guard(c.clone(), g.clone()));
            property_lines.push(at.clone());
        }
        let passed: BTreeSet<&String> = info.options().collect();
        for o in passed
            .into_iter()
            .filter(|o| info.has_option(o, &BTreeSet::new()) == Some(true))
        {
            properties.push(Property::Option(c.clone(), o.clone()));
            property_lines.push(at.clone());
        }
    }
    for d in &wrappers {
        properties.push(Property::Wrapper((*d).clone()));
        property_lines.push(None);
    }
    for (k, conf) in &e.effects {
        properties.push(Property::Effect(k.clone(), *conf));
        property_lines.push(None);
    }
    let mut shared = vec![0; properties.len()];
    let mut out = Vec::new();
    let mut excluded = Vec::new();
    let mut generated_files: HashMap<String, bool> = HashMap::new();
    for (id, rel) in related {
        let file = file_of(&id);
        let target = display_target(&id);
        if !(inputs.scope)(file) {
            continue;
        }
        if let Some(why) = (inputs.is_test)(file) {
            excluded.push((target, why));
            continue;
        }
        if *generated_files
            .entry(file.to_string())
            .or_insert_with(|| (inputs.read)(file).is_some_and(|t| generated(&t)))
        {
            excluded.push((target, "generated file"));
            continue;
        }
        let Some(symbol) = graph.symbol(&id)? else {
            continue;
        };
        let m = member(
            graph,
            store,
            inputs.source,
            &structs,
            &language(file),
            symbol.clone(),
        )?;
        let mut sibling = Sibling {
            symbol,
            target,
            relations: rel,
            divergences: vec![],
            unread: vec![],
            unresolved: m.unresolved.clone(),
        };
        for (i, p) in properties.iter().enumerate() {
            match diverges(i, p, &e, &m) {
                Compared::Has => shared[i] += 1,
                Compared::Covered => {}
                Compared::Unread(what) => {
                    if !sibling.unread.contains(&what) {
                        sibling.unread.push(what);
                    }
                }
                Compared::Diverges(d) => sibling.divergences.push(d),
            }
        }
        out.push(sibling);
    }
    Ok(SiblingReport {
        exemplar,
        properties,
        property_lines,
        shared,
        relations,
        siblings: out,
        excluded,
        omissions,
    })
}

enum Compared {
    Has,
    /// A divergence of the property's call already says it.
    Covered,
    Unread(String),
    Diverges(Divergence),
}

/// How sibling m compares with property p of exemplar e.
fn diverges(i: usize, p: &Property, e: &Member, m: &Member) -> Compared {
    let theirs = p.callee().map(|c| (&e.calls[c], m.calls.get(c)));
    let mut d = Divergence {
        property: i,
        kind: "",
        subject: p.subject(),
        confidence: 1.0,
        status: Support::Supported,
        uncertainty: vec![],
        evidence: vec![],
        lines: vec![],
    };
    let exemplar_line = |c: &str| format!("exemplar: {}", e.call_line(c));
    let missing = match (p, theirs) {
        (Property::Call(c), Some((_, None))) if m.reaches.contains(c) => return Compared::Has,
        (Property::Call(c), Some((ex, None))) => {
            d.kind = "missing-call";
            d.confidence = ex.confidence;
            d.evidence.push(exemplar_line(c));
            true
        }
        (Property::Call(_), _) => return Compared::Has,
        (_, Some((_, None))) => {
            let c = p.callee().unwrap_or_default();
            if m.reaches.contains(c) {
                return Compared::Unread(format!(
                    "{}: {c} is reached through another call",
                    p.subject()
                ));
            }
            return Compared::Covered;
        }
        (Property::Leading(c), Some((ex, Some(mine)))) => {
            let first = m.leading();
            if first.contains(c) {
                return Compared::Has;
            }
            d.kind = "late-call";
            d.subject = format!("{c} after another call");
            d.confidence = ex.confidence.min(mine.confidence);
            if let Some(f) = first.iter().next() {
                d.evidence.push(format!("first: {}", m.call_line(f)));
                d.lines.push(m.calls[*f].line);
            }
            d.evidence.push(format!("then: {}", m.call_line(c)));
            d.evidence.push(exemplar_line(c));
            d.lines.push(mine.line);
            false
        }
        (Property::Guard(c, g), Some((ex, Some(mine)))) => match &mine.guard {
            Some(Some(_)) => return Compared::Has,
            None => return Compared::Unread(format!("the condition before {c}")),
            Some(None) => {
                d.kind = "unguarded-call";
                d.subject = format!("{c} without a guard");
                d.confidence = ex.confidence.min(mine.confidence);
                d.evidence.push(m.call_line(c));
                d.evidence.push(format!("{} after {g}", exemplar_line(c)));
                d.lines.push(mine.line);
                false
            }
        },
        (Property::Option(c, o), Some((ex, Some(mine)))) => {
            match mine.has_option(o, &ex.slots_of(o)) {
                Some(true) => return Compared::Has,
                None => {
                    let gap = mine.why_unread(o);
                    return Compared::Unread(match gap {
                        Some(gap) => format!("the options passed to {c} ({})", gap.describe()),
                        None => format!("the options passed to {c}"),
                    });
                }
                Some(false) => {
                    d.kind = "missing-option";
                    let seen = ex.options().chain(mine.options());
                    d.subject = format!("{c} without {}", option_name(o, seen));
                    d.confidence = ex.confidence.min(mine.confidence);
                    d.evidence.extend(m.option_lines(c).concat());
                    d.evidence.extend(
                        e.option_lines(c)
                            .swap_remove(0)
                            .into_iter()
                            .map(|l| format!("exemplar: {l}")),
                    );
                    for r in &mine.reads {
                        d.lines.extend(r.built.iter().map(|(l, _)| *l as i64));
                        d.lines.push(r.line);
                    }
                    false
                }
            }
        }
        (Property::Wrapper(w), _) => {
            if m.decorators.contains(&format!("@{w}")) {
                return Compared::Has;
            }
            d.kind = "missing-wrapper";
            d.lines.push(m.symbol.range.start_line);
            false
        }
        (Property::Effect(k, conf), _) => {
            if m.effects.contains_key(k) {
                return Compared::Has;
            }
            d.kind = "missing-effect";
            d.confidence = *conf;
            d.uncertainty.push(format!(
                "effects are followed {EFFECT_DEPTH} calls deep from the sibling"
            ));
            true
        }
        (_, None) => unreachable!("a call property names a callee"),
    };
    // only gaps in the facts lower the status; a low confidence is stated, never counted
    if !d.uncertainty.is_empty() {
        d.status = Support::Partial;
    }
    if d.confidence < STRONG_CONFIDENCE {
        d.uncertainty.push(format!(
            "the calls are resolved at confidence {}",
            skim_core::js::to_fixed(d.confidence, 2)
        ));
    }
    if missing && !m.unresolved.is_empty() {
        d.uncertainty.push(format!(
            "the sibling has unresolved calls ({}), which may reach it",
            m.unresolved
                .iter()
                .map(|(l, n)| format!("{n} at line {l}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        d.status = Support::Inconclusive;
    }
    Compared::Diverges(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_keyword_arguments_or_object_literal_keys() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let read = |l: &str, c: &str| options_of(l, c).unwrap().options;
        assert_eq!(
            read(
                "python",
                "self.save(x, retries=3, timeout=f(a, b=1), key='a,b')"
            ),
            set(&["key", "retries", "timeout"])
        );
        assert_eq!(read("python", "f(a == b, c)"), set(&[]));
        assert_eq!(
            read(
                "typescript",
                "fetch(url, { method: 'POST', signal, headers: { a: 1 } })"
            ),
            set(&["headers", "method", "signal"])
        );
        assert_eq!(callee_name("jobs.py#Job.save"), "save");
    }

    #[test]
    fn go_options_are_struct_literal_fields_or_resolved_functional_options_and_unknown_otherwise() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let one = |n: &str, _: usize| {
            n.starts_with("With")
                .then(|| (n.to_string(), 0.85))
                .ok_or(Gap::Unresolved)
        };
        let dial: Option<&[(Slot, bool)]> = Some(&[(Slot::Other, false), (Slot::Other, true)]);
        let open: Option<&[(Slot, bool)]> = Some(&[(Slot::Other, false), (Slot::Struct, false)]);
        let logf: Option<&[(Slot, bool)]> = Some(&[(Slot::Data, false), (Slot::Data, true)]);
        assert_eq!(
            go_parameters("func (s *Store) Put(a, b string, n int, more ...Option) error"),
            Some((
                vec![
                    "string".into(),
                    "string".into(),
                    "int".into(),
                    "...Option".into()
                ],
                " error"
            ))
        );
        // the call's arguments, from a parse of a function whose body is the text and the call on its last line
        let read = |body: &str, callee: &str, slots: Option<&[(Slot, bool)]>| {
            let text = format!("package p\n\nfunc f(cfg0 *Config, in []Option) {{\n{body}\n}}\n");
            let tree = crate::lang::tree::parse("go", &text).unwrap();
            let f = tree.root().descendants_of_type(&["function_declaration"])[0];
            let line = 3 + body.lines().count();
            let args = crate::slice::go_args::calls(f, &[(line, callee)]).remove(0);
            go_options(args, slots, &one).map(|r| (r.options, r.confidence, r.built.len()))
        };
        assert_eq!(
            read(
                "\tDial(addr, WithTimeout(5*time.Second), opt.WithRetry(3))",
                "Dial",
                dial
            ),
            Ok((set(&["WithRetry", "WithTimeout"]), 0.85, 0))
        );
        assert_eq!(read("\tDial(addr)", "Dial", dial), Ok((set(&[]), 1.0, 0)));
        // a list or config built before the call in straight-line code is read, with the lines that built it
        assert_eq!(
            read(
                "\topts := []Option{WithTimeout(1)}\n\topts = append(opts, WithRetry(2))\n\tDial(addr, opts...)",
                "Dial",
                dial
            ),
            Ok((set(&["WithRetry", "WithTimeout"]), 0.85, 2))
        );
        assert_eq!(
            read(
                "\tcfg := Config{Timeout: 5}\n\tcfg.Retries = 2\n\ts.Open(name, &cfg)",
                "Open",
                open
            ),
            Ok((set(&["Retries", "Timeout"]), 1.0, 2))
        );
        // a variadic slot of data holds no options
        assert_eq!(
            read("\tlogf(\"%d\", n, m)", "logf", logf),
            Ok((set(&[]), 1.0, 0))
        );
        // a spread of what the function received, an unresolved or local option, a function value are not comparable
        assert_eq!(
            read("\tDial(addr, in...)", "Dial", dial),
            Err(Gap::Received)
        );
        assert_eq!(
            read("\tDial(addr, Retry(3))", "Dial", dial),
            Err(Gap::Unresolved)
        );
        assert_eq!(
            read(
                "\tWithRetry := mk\n\tDial(addr, WithRetry(3))",
                "Dial",
                dial
            ),
            Err(Gap::Unresolved)
        );
        assert_eq!(read("\tDial(addr, retry)", "Dial", dial), Err(Gap::Other));
        assert_eq!(
            read(
                "\topts := []Option{}\n\tif ok {\n\t\topts = append(opts, WithRetry(1))\n\t}\n\tDial(addr, opts...)",
                "Dial",
                dial
            ),
            Err(Gap::Conditional)
        );
        assert_eq!(
            read(
                "\ts.Open(name, &Config{Timeout: 5, Retries: f(a, b)})",
                "Open",
                open
            ),
            Ok((set(&["Retries", "Timeout"]), 1.0, 0))
        );
        // a positional literal, or a config built elsewhere, says nothing about its fields
        assert_eq!(
            read("\ts.Open(name, &Config{5, 3})", "Open", open),
            Err(Gap::Positional)
        );
        assert_eq!(
            read("\ts.Open(name, cfg0)", "Open", open),
            Err(Gap::Received)
        );
        assert_eq!(
            read("\tcfg := load()\n\ts.Open(name, cfg)", "Open", open),
            Err(Gap::Computed)
        );
        // an unrelated keyed literal is read where the callee is not indexed, and nothing else is
        assert_eq!(
            read("\tlog(Event{Kind: k})", "log", None),
            Ok((set(&["Kind"]), 1.0, 0))
        );
        assert_eq!(read("\tlog(k, v)", "log", None), Err(Gap::Other));
        assert_eq!(read("\tlog(k); log(v)", "log", None), Err(Gap::SameLine));
        assert_eq!(callee_name("ext:node:fs#readFile"), "readFile");
    }
}
