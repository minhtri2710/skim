//! Evidence packets: the one output contract shared by the CLI and the MCP server (src/output/packet.ts). Every operation
//! returns a packet; surfaces only render it (text with an optional token budget, or a JSON envelope).

use std::collections::BTreeSet;

use crate::js::{self, Object, Value};

/// The tools the MCP server serves; every other step is said with one of them, or has no MCP form.
pub const MCP_TOOLS: &[&str] = &[
    "explore", "discover", "context", "show", "refs", "trace", "slice", "review", "check", "audit",
];

/// A follow-up the reader can run verbatim. args are strings, numbers and booleans, in the order they are shown.
#[derive(Clone, Debug)]
pub struct NextStep {
    pub tool: &'static str,
    pub args: Object,
}

impl NextStep {
    pub fn new(tool: &'static str, args: Vec<(&str, Value)>) -> Self {
        NextStep {
            tool,
            args: args.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        }
    }
}

/// What the lines of a citation were taken from. Indexed: the text of an indexed file whose sha256 equals the content
/// hash of the index generation the answer's facts come from. Read: one read of a file the index does not hold.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Basis {
    #[serde(rename_all = "camelCase")]
    Indexed {
        generation: u64,
        source_hash: String,
    },
    #[serde(rename_all = "camelCase")]
    Read { source_hash: String },
}

/// Source lines start..=end of a file, verbatim, with what they were read from. Text and JSON render the same lines.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Citation {
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub lines: Vec<String>,
    pub basis: Basis,
}

impl Citation {
    pub fn new(file: impl Into<String>, start: usize, lines: Vec<String>, basis: Basis) -> Self {
        Citation {
            file: file.into(),
            start,
            end: start + lines.len() - usize::from(!lines.is_empty()),
            lines,
            basis,
        }
    }

    /// The lines as text shows them: "N| line".
    pub fn numbered(&self) -> Vec<String> {
        (self.start..)
            .zip(&self.lines)
            .map(|(n, l)| format!("{n}| {l}"))
            .collect()
    }

    /// The lines as a file view shows them: "N| line" with the numbers right-aligned.
    pub fn aligned(&self) -> Vec<String> {
        let width = self.end.to_string().len();
        (self.start..)
            .zip(&self.lines)
            .map(|(n, l)| format!("{n:>width$}| {l}"))
            .collect()
    }
}

/// How far the facts behind a claim settle it. Only gaps in the facts (a cut search, an unresolved call, a value read, a
/// tied route) lower it; confidence, model verdicts and relevance never raise it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Support {
    /// The facts state it and nothing indexed points past them.
    Supported,
    /// What is shown holds, and the facts point at more that is not shown.
    Partial,
    /// The facts cannot settle it either way.
    Inconclusive,
    /// Other indexed facts state the opposite.
    Contradicted,
}

impl Support {
    pub fn name(self) -> &'static str {
        match self {
            Support::Supported => "supported",
            Support::Partial => "partial",
            Support::Inconclusive => "inconclusive",
            Support::Contradicted => "contradicted",
        }
    }
}

/// The claim a section makes, with why it is not supported (the gaps, each with where it is).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Claim {
    pub status: Support,
    pub reasons: Vec<String>,
}

impl Claim {
    /// Supported without gaps; else status, with the gaps as reasons.
    pub fn unless(gaps: Vec<String>, status: Support) -> Claim {
        Claim {
            status: if gaps.is_empty() {
                Support::Supported
            } else {
                status
            },
            reasons: gaps,
        }
    }

    /// The line text shows for a claim that is not supported.
    pub fn line(&self) -> Option<String> {
        (self.status != Support::Supported).then(|| {
            format!(
                "status: {}: {}",
                self.status.name(),
                self.reasons.join("; ")
            )
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub title: String,
    /// The lines in reading order; a budget keeps the required ones and then the first of the others.
    pub lines: Vec<String>,
    /// Indexes of the lines a budget must keep (guards, counterevidence, a claim's status, the steps of a path). A
    /// section holding some is dropped only after every section without; dropping it makes the answer insufficient.
    pub required: Vec<usize>,
    /// Under a tight budget, sections with lower priority are dropped first (default 0; ties drop later sections first).
    pub priority: i64,
    /// What the answer is about (the symbol, the names to choose from): never replaced by a reference to an earlier answer.
    pub essential: bool,
    /// The source lines the section prints, as structured citations: one citation's lines are the section's last lines.
    pub citations: Vec<Citation>,
    /// What the section concludes and how far the facts settle it; text shows it first unless it is supported.
    pub claim: Option<Claim>,
    /// Groups of optional lines a budget keeps before the other optional ones, in order, each whole or not at all (a
    /// guard with its exits, an effect).
    pub preferred: Vec<Vec<usize>>,
    /// The elements of the packet's data the section shows, by the line showing each (None: the section as a whole):
    /// a budget keeps an element whole when it keeps a line of it, and leaves it out of the data with its lines.
    pub items: Vec<(Option<usize>, Item)>,
}

/// One element of an array of a packet's data: the path to the array (object keys, and indexes of enclosing arrays;
/// none: the data is the array) and its index there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Item {
    pub array: Vec<String>,
    pub index: usize,
}

impl Item {
    pub fn new(array: &[&str], index: usize) -> Item {
        Item {
            array: array.iter().map(|k| k.to_string()).collect(),
            index,
        }
    }

    /// The item inside the data under key: how a combined packet binds the items of its parts.
    pub fn under(mut self, key: &str) -> Item {
        self.array.insert(0, key.to_string());
        self
    }
}

impl Section {
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Section {
            title: title.into(),
            lines,
            ..Section::default()
        }
    }

    /// The section with its claim: a claim that is not supported leads its lines.
    pub fn claim(mut self, claim: Claim) -> Self {
        if let Some(line) = claim.line() {
            self.lines.insert(0, line);
            for i in self
                .required
                .iter_mut()
                .chain(self.preferred.iter_mut().flatten())
                .chain(self.items.iter_mut().filter_map(|(l, _)| l.as_mut()))
            {
                *i += 1;
            }
            self.required.insert(0, 0);
        }
        self.claim = Some(claim);
        self
    }

    /// The section with these lines required under a budget.
    pub fn require(mut self, lines: impl IntoIterator<Item = usize>) -> Self {
        self.required.extend(lines);
        self.required.sort_unstable();
        self.required.dedup();
        debug_assert!(self.required.iter().all(|&i| i < self.lines.len()));
        self
    }

    /// The section with these groups of optional lines kept before the others under a budget, in this order, each
    /// whole or not at all.
    pub fn prefer(mut self, groups: impl IntoIterator<Item = Vec<usize>>) -> Self {
        self.preferred
            .extend(groups.into_iter().filter(|g| !g.is_empty()));
        debug_assert!(
            self.preferred
                .iter()
                .flatten()
                .all(|&i| i < self.lines.len())
        );
        self
    }

    /// The section with its lines from on showing these elements of the data array at path, one each, in order.
    pub fn items(mut self, array: &[&str], from: usize, elements: std::ops::Range<usize>) -> Self {
        self.items.extend(
            elements
                .enumerate()
                .map(|(k, i)| (Some(from + k), Item::new(array, i))),
        );
        debug_assert!(
            self.items
                .iter()
                .all(|(l, _)| l.is_none_or(|l| l < self.lines.len()))
        );
        self
    }

    /// The section showing this element of the data as a whole: kept with the section.
    pub fn whole(mut self, item: Item) -> Self {
        self.items.push((None, item));
        self
    }

    /// The indexes kept with up to optional lines besides the required ones, in order: the preferred groups in their
    /// order while each fits whole, then the others from the top; no optional line goes before a preferred group that
    /// does not fit. A section without required lines keeps at least one line, or its first preferred group.
    fn kept(&self, optional: usize) -> Vec<usize> {
        let least = if self.required.is_empty() {
            self.preferred.first().map_or(1, Vec::len)
        } else {
            0
        };
        let mut free = optional.max(least);
        let mut out: BTreeSet<usize> = self.required.iter().copied().collect();
        for g in &self.preferred {
            let new: Vec<usize> = g.iter().copied().filter(|i| !out.contains(i)).collect();
            if new.len() > free {
                return out.into_iter().collect();
            }
            free -= new.len();
            out.extend(new);
        }
        for i in 0..self.lines.len() {
            if free == 0 {
                break;
            }
            if out.insert(i) {
                free -= 1;
            }
        }
        out.into_iter().collect()
    }

    /// Where its one citation starts among the lines, when it has exactly one.
    fn cited_from(&self) -> Option<(usize, &Citation)> {
        match self.citations.as_slice() {
            [c] if self.lines.len() >= c.lines.len() => Some((self.lines.len() - c.lines.len(), c)),
            _ => None,
        }
    }

    /// The line saying lines a..b are not shown, with the command that shows them when they are source lines.
    fn omitted(&self, a: usize, b: usize, surface: Surface) -> String {
        let n = b - a;
        match self.cited_from() {
            Some((from, c)) if a >= from => {
                let (x, y) = (c.start + a - from, c.start + b - 1 - from);
                let show = NextStep::new(
                    "show",
                    vec![("targets", Value::str(format!("{}:{x}-{y}", c.file)))],
                );
                format!(
                    "... {n} lines omitted ({x}-{y}): {}",
                    render_step(&show, surface).expect("show renders on every surface")
                )
            }
            _ => format!("... {n} lines omitted"),
        }
    }

    /// Its citations cut to the kept lines: one citation per run of kept source lines.
    fn kept_citations(&self, kept: &[usize]) -> Vec<Citation> {
        let Some((from, c)) = self.cited_from() else {
            return self.citations.clone();
        };
        let mut out: Vec<Citation> = Vec::new();
        let mut run: Vec<usize> = Vec::new();
        let mut flush = |run: &mut Vec<usize>| {
            if let (Some(&a), Some(&b)) = (run.first(), run.last()) {
                out.push(Citation::new(
                    c.file.clone(),
                    c.start + a,
                    c.lines[a..=b].to_vec(),
                    c.basis.clone(),
                ));
            }
            run.clear();
        };
        for i in kept.iter().filter(|&&i| i >= from).map(|i| i - from) {
            if run.last().is_some_and(|&l| l + 1 != i) {
                flush(&mut run);
            }
            run.push(i);
        }
        flush(&mut run);
        out
    }

    /// A section that prints one citation (as lines renders it).
    pub fn cited(
        title: impl Into<String>,
        citation: Citation,
        lines: fn(&Citation) -> Vec<String>,
    ) -> Self {
        Section {
            title: title.into(),
            lines: lines(&citation),
            citations: vec![citation],
            ..Section::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceSource {
    pub source: String,
    pub confidence: f64,
}

impl EvidenceSource {
    pub fn new(source: &str, confidence: f64) -> Self {
        EvidenceSource {
            source: source.into(),
            confidence,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Packet {
    pub title: String,
    pub sections: Vec<Section>,
    /// Provenance of the facts the packet is built from; empty for packets that state no facts.
    pub evidence: Vec<EvidenceSource>,
    pub caveats: Vec<String>,
    pub next: Vec<NextStep>,
    pub data: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Cli,
    Mcp,
}

pub const STATIC_CAVEAT: &str = "static evidence from source and types, no runtime proof: dynamic dispatch, reflection and config-driven calls are not seen";
/// The smallest budget a surface accepts: the least that holds an answer saying it is insufficient, in either form.
pub const MIN_BUDGET: usize = 50;
const MAX_NEXT: usize = 6;
const LINE_STEPS: [usize; 6] = [40, 20, 10, 5, 3, 1];

pub fn estimate_tokens(text: &str) -> usize {
    js::utf16_len(text).div_ceil(4)
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Confidence {
    /// high: every fact >= 0.95; medium: >= 0.7; low otherwise.
    pub label: &'static str,
    pub sources: Vec<String>,
    pub min: f64,
}

pub fn confidence_of(evidence: &[EvidenceSource]) -> Option<Confidence> {
    if evidence.is_empty() {
        return None;
    }
    let min = evidence
        .iter()
        .map(|e| e.confidence)
        .fold(f64::INFINITY, f64::min);
    let mut sources: Vec<String> = evidence
        .iter()
        .map(|e| e.source.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut sources);
    Some(Confidence {
        label: if min >= 0.95 {
            "high"
        } else if min >= 0.7 {
            "medium"
        } else {
            "low"
        },
        sources,
        min,
    })
}

pub fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

fn shell_quote(s: &str) -> String {
    if crate::re!(r"^[\w./:@#,=+-]+$").test(s) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn arg(a: &Object, k: &str) -> Option<String> {
    a.get(k).map(js::to_display)
}

fn is_true(a: &Object, k: &str) -> bool {
    a.get(k) == Some(&Value::Bool(true))
}

fn must(a: &Object, k: &str) -> String {
    arg(a, k).unwrap_or_else(|| panic!("next step lacks {k}"))
}

fn cli_words(tool: &str, a: &Object) -> Vec<String> {
    let mut w: Vec<String> = Vec::new();
    let mut push = |s: Option<String>| {
        if let Some(s) = s {
            w.push(s);
        }
    };
    match tool {
        "explore" => {
            push(Some("explore".into()));
            push(arg(a, "query"));
            push(arg(a, "scope").map(|s| format!("--scope={s}")));
            push(arg(a, "depth").map(|s| format!("--depth={s}")));
        }
        "index" => push(Some("index".into())),
        "symbol_search" => {
            push(Some("query".into()));
            push(Some("symbol".into()));
            push(Some(must(a, "query")));
        }
        "outline" => {
            push(Some("outline".into()));
            push(Some(must(a, "file")));
        }
        "context" => {
            push(Some("context".into()));
            push(Some(must(a, "target")));
        }
        "refs" => {
            push(Some("refs".into()));
            push(Some(must(a, "target")));
            push(arg(a, "kind").map(|s| format!("--kind={s}")));
        }
        "callers" | "callees" => {
            push(Some("query".into()));
            push(Some(tool.into()));
            push(Some(must(a, "target")));
            push(arg(a, "depth").map(|s| format!("--depth={s}")));
        }
        "path" => {
            push(Some("query".into()));
            push(Some("path".into()));
            push(Some(must(a, "from")));
            push(Some(must(a, "to")));
        }
        "slice" => {
            push(Some("slice".into()));
            push(Some(must(a, "target")));
            push(Some(format!("--{}", must(a, "mode"))));
            push(is_true(a, "effects").then(|| "--effects".to_string()));
        }
        "blast" => {
            push(Some("blast".into()));
            push(arg(a, "base").map(|s| format!("--base={s}")));
            push(arg(a, "head").map(|s| format!("--head={s}")));
        }
        "check" => {
            push(Some("check".into()));
            push(is_true(a, "all").then(|| "--all".to_string()));
            push(arg(a, "rule").map(|s| format!("--rule={s}")));
            push(arg(a, "newSince").map(|s| format!("--new-since={s}")));
        }
        "guide" => push(Some("guide".into())),
        "show" => {
            push(Some("show".into()));
            push(Some(must(a, "targets")));
        }
        "discover" => {
            push(Some("discover".into()));
            push(Some(must(a, "query")));
            push(arg(a, "in").map(|s| format!("--in={s}")));
            push(is_true(a, "regex").then(|| "--regex".to_string()));
            push(arg(a, "scope").map(|s| format!("--scope={s}")));
        }
        "deps" => {
            push(Some("deps".into()));
            push(Some(must(a, "file")));
        }
        "overview" => {
            push(Some("overview".into()));
            push(arg(a, "scope").map(|s| format!("--scope={s}")));
        }
        "map" => {
            push(Some("map".into()));
            push(arg(a, "focus").map(|s| format!("--focus={s}")));
            push(arg(a, "budget").map(|s| format!("--budget={s}")));
        }
        "prune" => {
            push(Some("prune".into()));
            push(Some(must(a, "action")));
            push(Some(must(a, "path")));
        }
        "reproduce" => {
            push(Some("reproduce".into()));
            push(Some("--verify".into()));
            push(Some(must(a, "verify")));
        }
        "contract" => {
            push(Some("contract".into()));
            push(Some(must(a, "target")));
        }
        "surface" => {
            push(Some("surface".into()));
            push(arg(a, "scope").map(|s| format!("--scope={s}")));
        }
        "compare" => {
            push(Some("compare".into()));
            push(Some(must(a, "a")));
            push(Some(must(a, "b")));
        }
        "audit" => {
            push(Some("audit".into()));
            push(is_true(a, "refresh").then(|| "--refresh".to_string()));
        }
        "graph" => {
            push(Some("graph".into()));
            push(arg(a, "level").map(|s| format!("--level={s}")));
            push(arg(a, "focus").map(|s| format!("--focus={s}")));
        }
        "review" => {
            push(Some("review".into()));
            push(
                (a.get("mode").and_then(Value::as_str) == Some("staged"))
                    .then(|| "--staged".to_string()),
            );
            push(
                (a.get("mode").and_then(Value::as_str) == Some("branch"))
                    .then(|| "--all".to_string()),
            );
        }
        other => unreachable!("unknown tool {other}"),
    }
    w
}

fn with(first: Vec<(&str, Option<Value>)>) -> Object {
    first
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k.to_string(), v)))
        .collect()
}

/// The MCP call of a step; None when MCP has no such tool (the index refreshes itself, the guide is the server's instructions).
fn mcp_form(tool: &str, a: &Object) -> Option<(&'static str, Object)> {
    let get = |k: &str| a.get(k).cloned();
    Some(match tool {
        "explore" => ("explore", a.clone()),
        "index" | "guide" | "compare" | "reproduce" | "prune" => return None,
        "symbol_search" => ("discover", with(vec![("query", get("query"))])),
        "outline" => ("explore", with(vec![("scope", get("file"))])),
        "overview" => ("explore", with(vec![("scope", get("scope"))])),
        "map" => ("explore", Object::new()),
        "context" => ("context", a.clone()),
        "refs" => ("refs", a.clone()),
        "show" => ("show", a.clone()),
        "discover" => ("discover", a.clone()),
        "callers" | "callees" => {
            let mut o = Object::new();
            o.insert("mode".into(), Value::str(tool));
            for (k, v) in a.iter() {
                o.insert(k, v.clone());
            }
            ("trace", o)
        }
        "path" => (
            "trace",
            with(vec![
                ("mode", Some(Value::str("path"))),
                ("target", get("from")),
                ("to", get("to")),
                ("depth", get("depth")),
            ]),
        ),
        "deps" => (
            "trace",
            with(vec![
                ("mode", Some(Value::str("deps"))),
                ("target", get("file")),
            ]),
        ),
        "graph" => (
            "trace",
            with(vec![
                ("mode", Some(Value::str("graph"))),
                ("level", get("level")),
                ("target", get("focus")),
            ]),
        ),
        "contract" => (
            "trace",
            with(vec![
                ("mode", Some(Value::str("contract"))),
                ("target", get("target")),
            ]),
        ),
        "surface" => (
            "trace",
            with(vec![
                ("mode", Some(Value::str("surface"))),
                ("target", get("scope")),
            ]),
        ),
        "slice" => ("slice", a.clone()),
        "blast" | "review" => ("review", a.clone()),
        "check" => ("check", a.clone()),
        "audit" => ("audit", a.clone()),
        other => unreachable!("unknown tool {other}"),
    })
}

/// A step as a command of the surface; None when the surface has no form of it.
pub fn render_step(step: &NextStep, surface: Surface) -> Option<String> {
    match surface {
        Surface::Mcp => mcp_form(step.tool, &step.args)
            .map(|(t, a)| format!("skim_{t} {}", Value::Object(a).to_json())),
        Surface::Cli => {
            let words = cli_words(step.tool, &step.args);
            Some(
                std::iter::once("skim".to_string())
                    .chain(words.iter().map(|w| shell_quote(w)))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        }
    }
}

fn unique_steps(steps: &[NextStep], surface: Surface) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    steps
        .iter()
        .filter_map(|s| render_step(s, surface))
        .filter(|s| seen.insert(s.clone()))
        .take(MAX_NEXT)
        .collect()
}

/// How much of the caveats and Next lines a layout keeps.
#[derive(Clone, Copy)]
struct Meta {
    /// Caveats kept, in order; the rest are counted in one line.
    caveats: usize,
    /// Characters kept of each caveat.
    chars: usize,
    /// Next steps kept.
    next: usize,
}

/// Metadata is compacted only when the most important section, cut to one line, does not fit with it.
const META_STEPS: [Meta; 5] = [
    Meta {
        caveats: usize::MAX,
        chars: usize::MAX,
        next: MAX_NEXT,
    },
    Meta {
        caveats: usize::MAX,
        chars: 160,
        next: 3,
    },
    Meta {
        caveats: 3,
        chars: 100,
        next: 2,
    },
    Meta {
        caveats: 1,
        chars: 60,
        next: 1,
    },
    Meta {
        caveats: 0,
        chars: 0,
        next: 0,
    },
];

/// What a budget keeps of a packet, for text and JSON alike: the lines of each section (None: the section is dropped),
/// how much of the metadata, and the caveats saying what was cut.
#[derive(Clone)]
struct Selection {
    kept: Vec<Option<Vec<usize>>>,
    meta: Meta,
    caveats: Vec<String>,
    /// A section with required lines is left out: the answer says it is insufficient.
    short: bool,
}

impl Selection {
    fn new(packet: &Packet, optional: usize, dropped: &BTreeSet<usize>, meta: Meta) -> Self {
        Selection {
            kept: packet
                .sections
                .iter()
                .enumerate()
                .map(|(i, s)| (!dropped.contains(&i)).then(|| s.kept(optional)))
                .collect(),
            meta,
            caveats: Vec::new(),
            short: false,
        }
    }

    fn shown<'s, 'p>(
        &'s self,
        packet: &'p Packet,
    ) -> impl Iterator<Item = (&'p Section, &'s [usize])> + use<'s, 'p> {
        packet
            .sections
            .iter()
            .zip(&self.kept)
            .filter_map(|(s, k)| k.as_deref().map(|k| (s, k)))
    }
}

/// The first n UTF-16 units of text, without a dangling high surrogate.
fn cut_at(text: &str, n: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut end = n.min(units.len());
    if end > 0 && (0xD800..0xDC00).contains(&units[end - 1]) {
        end -= 1;
    }
    String::from_utf16_lossy(&units[..end])
}

fn clip_text(text: &str, chars: usize) -> String {
    if js::utf16_len(text) > chars {
        format!("{}...", cut_at(text, chars))
    } else {
        text.to_string()
    }
}

fn layout(packet: &Packet, surface: Surface, l: &Selection) -> String {
    let mut out = vec![format!("# {}", packet.title)];
    if let Some(c) = confidence_of(&packet.evidence) {
        out.push(format!(
            "confidence: {} ({}; min {})",
            c.label,
            c.sources.join(", "),
            js::to_fixed(c.min, 2)
        ));
    }
    let kept = packet.caveats.len().min(l.meta.caveats);
    for caveat in &packet.caveats[..kept] {
        out.push(format!("caveat: {}", clip_text(caveat, l.meta.chars)));
    }
    if kept < packet.caveats.len() {
        out.push(format!(
            "caveat: {} more caveats omitted by the budget",
            packet.caveats.len() - kept
        ));
    }
    for caveat in &l.caveats {
        out.push(format!("caveat: {caveat}"));
    }
    let mut shown = 0;
    for (s, kept) in l.shown(packet) {
        shown += 1;
        out.push(String::new());
        out.push(format!("## {}", s.title));
        let mut next = 0;
        for &k in kept {
            if k > next {
                out.push(s.omitted(next, k, surface));
            }
            out.push(s.lines[k].clone());
            next = k + 1;
        }
        if next < s.lines.len() {
            out.push(s.omitted(next, s.lines.len(), surface));
        }
    }
    if shown < packet.sections.len() {
        out.push(String::new());
        out.push(format!(
            "... {} sections omitted",
            packet.sections.len() - shown
        ));
    }
    let steps = unique_steps(&packet.next, surface);
    let next = &steps[..steps.len().min(l.meta.next)];
    if !steps.is_empty() {
        out.push(String::new());
        out.push("Next:".into());
        out.extend(next.iter().map(|n| format!("  {n}")));
    }
    if next.len() < steps.len() {
        out.push(format!(
            "  ... {} more steps omitted",
            steps.len() - next.len()
        ));
    }
    out.join("\n")
}

/// What a budget keeps, the same for text and JSON. Every section keeps its required lines and a shrinking prefix of
/// the others; then sections are dropped by priority, those holding required lines last, down to the most important
/// one; only when that does not fit beside them are the caveats and Next lines cut too, and the sections tried again.
/// A caveat records the compaction; dropping a section with required lines makes the answer insufficient, and a caveat
/// says so with what the required evidence needs. None: the packet fits whole. Err: nothing fits, not even bare.
fn select(
    packet: &Packet,
    budget: usize,
    size: &dyn Fn(&Selection) -> usize,
) -> std::result::Result<Selection, Selection> {
    let fits = |s: &Selection| size(s) <= budget;
    let compacted = format!(
        "output compacted to fit a budget of {budget} tokens; narrow the target or raise the budget for more"
    );
    let mut order: Vec<(usize, bool, i64)> = packet
        .sections
        .iter()
        .enumerate()
        .map(|(i, s)| (i, !s.required.is_empty(), s.priority))
        .collect();
    order.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)).then(b.0.cmp(&a.0)));
    let drop_order: Vec<usize> = order.into_iter().map(|d| d.0).collect();
    let free = packet
        .sections
        .iter()
        .filter(|s| s.required.is_empty())
        .count();
    let needed = std::cell::OnceCell::new();
    let needed = || {
        *needed.get_or_init(|| {
            size(&Selection {
                caveats: vec![compacted.clone()],
                ..Selection::new(
                    packet,
                    0,
                    &BTreeSet::new(),
                    META_STEPS[META_STEPS.len() - 1],
                )
            })
        })
    };
    let at = |optional: usize, k: usize, meta: Meta| {
        let dropped: BTreeSet<usize> = drop_order.iter().take(k).copied().collect();
        let mut s = Selection::new(packet, optional, &dropped, meta);
        s.caveats.push(compacted.clone());
        if k > free {
            s.short = true;
            s.caveats.push(format!(
                "insufficient: required evidence needs about {} tokens; {} such section{} omitted",
                needed(),
                k - free,
                if k - free == 1 { "" } else { "s" }
            ));
        }
        s
    };
    // each dropped section shortens the answer, so the fewest drops in lo..=hi that fit are found by bisection
    let fewest = |lo: usize, hi: usize, meta: Meta| {
        let (mut lo, mut hi) = (lo, hi);
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if fits(&at(0, mid, meta)) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Some(at(0, hi, meta)).filter(|s| fits(s))
    };
    let last = drop_order.len().saturating_sub(1);
    for meta in META_STEPS {
        for optional in LINE_STEPS.into_iter().chain([0]) {
            let s = at(optional, 0, meta);
            if fits(&s) {
                return Ok(s);
            }
        }
        if let Some(s) = fewest(1, free.min(last), meta) {
            return Ok(s);
        }
    }
    // the required evidence does not fit even without the metadata: the answer says it is insufficient
    if let Some(s) = fewest(free + 1, last, META_STEPS[META_STEPS.len() - 1]) {
        return Ok(s);
    }
    let mut bare = at(0, drop_order.len(), META_STEPS[META_STEPS.len() - 1]);
    bare.kept.iter_mut().for_each(|k| *k = None);
    if fits(&bare) { Ok(bare) } else { Err(bare) }
}

/// What ends the text a surface sends: the CLI prints a final newline, MCP sends the text as it is.
fn text_end(surface: Surface) -> &'static str {
    match surface {
        Surface::Cli => "\n",
        Surface::Mcp => "",
    }
}

fn text_of(packet: &Packet, surface: Surface, s: &Selection) -> String {
    format!("{}{}", layout(packet, surface, s), text_end(surface))
}

/// The text a surface sends, as it sends it. With a budget (tokens, ceil(UTF-16 units / 4) of everything sent, final
/// newline included; at least MIN_BUDGET) the packet is compacted deterministically by select and always fits; a
/// budget too small for any of it cuts the text, with a marker saying it is insufficient.
pub fn render_text(packet: &Packet, surface: Surface, budget: Option<usize>) -> String {
    let full = text_of(
        packet,
        surface,
        &Selection::new(packet, usize::MAX, &BTreeSet::new(), META_STEPS[0]),
    );
    let Some(budget) = budget else { return full };
    assert!(budget >= MIN_BUDGET, "a budget is at least {MIN_BUDGET}");
    if estimate_tokens(&full) <= budget {
        return full;
    }
    let size = |s: &Selection| estimate_tokens(&text_of(packet, surface, s));
    let bare = match select(packet, budget, &size) {
        Ok(s) => return text_of(packet, surface, &s),
        Err(bare) => layout(packet, surface, &bare),
    };
    let marker = format!(
        "\n... insufficient: cut to the budget of {budget} tokens{}",
        text_end(surface)
    );
    format!(
        "{}{marker}",
        cut_at(&bare, budget * 4 - js::utf16_len(&marker))
    )
}

/// The elements at these indexes of the array at path left out of v.
/// Returns the number of elements actually removed (0 if the JSON pointer does not match an array in v).
fn remove(v: &mut Value, path: &[String], gone: &BTreeSet<usize>) -> usize {
    match (path.split_first(), v) {
        (None, Value::Array(a)) => {
            let before = a.len();
            let mut i = 0;
            a.retain(|_| {
                i += 1;
                !gone.contains(&(i - 1))
            });
            before - a.len()
        }
        (Some((k, rest)), Value::Object(o)) => {
            let Some(mut x) = o.get(k).cloned() else {
                return 0;
            };
            let removed = remove(&mut x, rest, gone);
            if removed > 0 {
                o.insert(k.clone(), x);
            }
            removed
        }
        (Some((k, rest)), Value::Array(a)) => {
            let Some(i) = k.parse::<usize>().ok().filter(|&i| i < a.len()) else {
                return 0;
            };
            remove(&mut a[i], rest, gone)
        }
        _ => 0,
    }
}

/// Counts UTF-16 code units of UTF-8 bytes streamed by serde_json without allocating a String.
#[derive(Default)]
struct Utf16Counter {
    units: usize,
    pending: [u8; 4],
    pending_len: usize,
}

impl Utf16Counter {
    fn feed(&mut self, bytes: &[u8]) {
        let mut slice = bytes;
        if self.pending_len > 0 {
            while self.pending_len < 4 && !slice.is_empty() {
                self.pending[self.pending_len] = slice[0];
                self.pending_len += 1;
                slice = &slice[1..];
                if let Ok(s) = std::str::from_utf8(&self.pending[..self.pending_len]) {
                    self.units += js::utf16_len(s);
                    self.pending_len = 0;
                    break;
                }
            }
        }
        if slice.is_empty() {
            return;
        }
        match std::str::from_utf8(slice) {
            Ok(s) => self.units += js::utf16_len(s),
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0
                    && let Ok(s) = std::str::from_utf8(&slice[..valid])
                {
                    self.units += js::utf16_len(s);
                }
                let rem = &slice[valid..];
                let n = rem.len().min(4);
                self.pending[..n].copy_from_slice(&rem[..n]);
                self.pending_len = n;
            }
        }
    }
}

impl std::io::Write for Utf16Counter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.feed(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Token count of serialized JSON for any Serialize envelope without allocating the JSON String.
fn json_tokens<T: serde::Serialize>(value: &T, surface: Surface) -> usize {
    let mut counter = Utf16Counter::default();
    serde_json::to_writer(&mut counter, value).expect("packet is JSON");
    if surface == Surface::Cli {
        counter.units += 1;
    }
    counter.units.div_ceil(4)
}

/// Streaming projection of a Value with elements in gone skipped during serialization (no Value clone).
struct ProjectedValue<'a> {
    value: &'a Value,
    gone: &'a [(&'a [String], BTreeSet<usize>)],
    depth: usize,
}

impl serde::Serialize for ProjectedValue<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        if self.gone.is_empty() {
            return self.value.serialize(serializer);
        }
        match self.value {
            Value::Array(items) => {
                let drop_here = self
                    .gone
                    .iter()
                    .find(|(p, _)| p.len() == self.depth)
                    .map(|(_, idx)| idx);
                let has_deeper = self.gone.iter().any(|(p, _)| p.len() > self.depth);
                let mut seq = serializer.serialize_seq(None)?;
                for (i, item) in items.iter().enumerate() {
                    if drop_here.is_some_and(|idx| idx.contains(&i)) {
                        continue;
                    }
                    if has_deeper {
                        let key = i.to_string();
                        let sub: Vec<_> = self
                            .gone
                            .iter()
                            .filter(|(p, _)| p.len() > self.depth && p[self.depth] == key)
                            .cloned()
                            .collect();
                        seq.serialize_element(&ProjectedValue {
                            value: item,
                            gone: &sub,
                            depth: self.depth + 1,
                        })?;
                    } else {
                        seq.serialize_element(item)?;
                    }
                }
                seq.end()
            }
            Value::Object(obj) => {
                let mut map = serializer.serialize_map(Some(obj.len()))?;
                for (k, v) in obj.iter() {
                    let sub: Vec<_> = self
                        .gone
                        .iter()
                        .filter(|(p, _)| p.len() > self.depth && p[self.depth] == k)
                        .cloned()
                        .collect();
                    if sub.is_empty() {
                        map.serialize_entry(&k, v)?;
                    } else {
                        map.serialize_entry(
                            &k,
                            &ProjectedValue {
                                value: v,
                                gone: &sub,
                                depth: self.depth + 1,
                            },
                        )?;
                    }
                }
                map.end()
            }
            _ => self.value.serialize(serializer),
        }
    }
}

/// Checks how many elements of gone actually exist in v at path (0 if the pointer does not match).
fn count_removable(v: &Value, path: &[String], gone: &BTreeSet<usize>) -> usize {
    match (path.split_first(), v) {
        (None, Value::Array(a)) => gone.iter().filter(|&&i| i < a.len()).count(),
        (Some((k, rest)), Value::Object(o)) => {
            o.get(k).map_or(0, |x| count_removable(x, rest, gone))
        }
        (Some((k, rest)), Value::Array(a)) => k
            .parse::<usize>()
            .ok()
            .and_then(|i| a.get(i))
            .map_or(0, |x| count_removable(x, rest, gone)),
        _ => 0,
    }
}

/// The JSON Pointer (RFC 6901) of an array of the data, from the envelope's data.
fn pointer(path: &[String]) -> String {
    path.iter()
        .map(|k| format!("/{}", k.replace('~', "~0").replace('/', "~1")))
        .collect()
}

/// Computes the arrays and element indexes omitted by s, together with the Omitted records.
/// Any binding whose JSON pointer does not match an array in packet.data is ignored safely.
fn projection_plan<'a>(
    packet: &'a Packet,
    s: &Selection,
) -> (Vec<(&'a [String], BTreeSet<usize>)>, Vec<Omitted>) {
    let mut shown: std::collections::BTreeMap<&Item, bool> = std::collections::BTreeMap::new();
    for (sec, kept) in packet.sections.iter().zip(&s.kept) {
        for (line, item) in &sec.items {
            let on = kept.as_ref().is_some_and(|k| match line {
                Some(l) => k.binary_search(l).is_ok(),
                None => true,
            });
            *shown.entry(item).or_default() |= on;
        }
    }
    // an element holding one that is shown is shown: its path runs through it
    let held: Vec<Item> = shown
        .iter()
        .filter(|(_, on)| **on)
        .flat_map(|(item, _)| {
            (0..item.array.len()).filter_map(|n| {
                Some(Item {
                    array: item.array[..n].to_vec(),
                    index: item.array[n].parse().ok()?,
                })
            })
        })
        .collect();
    for h in &held {
        if let Some(on) = shown.get_mut(h) {
            *on = true;
        }
    }
    let mut gone: std::collections::BTreeMap<&[String], BTreeSet<usize>> =
        std::collections::BTreeMap::new();
    for (item, _) in shown.into_iter().filter(|(_, on)| !on) {
        gone.entry(&item.array).or_default().insert(item.index);
    }
    if gone.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // an array inside an element left out goes with it: it is neither cut nor counted on its own
    let inside = |path: &[String]| {
        (0..path.len()).any(|n| {
            gone.get(&path[..n])
                .zip(path[n].parse::<usize>().ok())
                .is_some_and(|(idx, i)| idx.contains(&i))
        })
    };
    let gone: Vec<(&[String], BTreeSet<usize>)> = gone
        .iter()
        .filter(|(p, _)| !inside(p))
        .map(|(p, i)| (*p, i.clone()))
        .collect();
    // where an inner array is once the elements before it in outer arrays are left out
    let moved = |path: &[String]| -> Vec<String> {
        (0..path.len())
            .map(|n| {
                match (
                    path[n].parse::<usize>(),
                    gone.iter().find(|(p, _)| *p == &path[..n]),
                ) {
                    (Ok(i), Some((_, idx))) => (i - idx.range(..i).count()).to_string(),
                    _ => path[n].clone(),
                }
            })
            .collect()
    };
    let omitted = gone
        .iter()
        .filter_map(|(path, idx)| {
            let items = count_removable(&packet.data, path, idx);
            (items > 0).then(|| Omitted {
                at: pointer(&moved(path)),
                items,
            })
        })
        .collect();
    (gone, omitted)
}

/// The data a selection keeps: an element bound to lines (Section::items) is kept whole when the selection keeps a
/// line showing it and left out otherwise, so the data never holds a part of an element or one the text does not
/// show; data bound to no line is kept whole. With how many elements each array left out.
fn projected<'a>(packet: &'a Packet, s: &Selection) -> (std::borrow::Cow<'a, Value>, Vec<Omitted>) {
    let (mut gone, omitted) = projection_plan(packet, s);
    if omitted.is_empty() {
        return (std::borrow::Cow::Borrowed(&packet.data), Vec::new());
    }
    let mut data = packet.data.clone();
    // inner arrays first: leaving out an element of an outer one moves the indexes inside it
    gone.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    for (path, idx) in &gone {
        remove(&mut data, path, idx);
    }
    (std::borrow::Cow::Owned(data), omitted)
}

/// Elements of an array of the data a budget left out with the lines showing them: at is its JSON Pointer in data.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Omitted {
    at: String,
    items: usize,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Envelope<'a> {
    title: String,
    confidence: Option<Confidence>,
    caveats: Vec<String>,
    next: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    citations: Vec<Citation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    claims: Vec<SectionClaim<'a>>,
    data: std::borrow::Cow<'a, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    omitted: Vec<Omitted>,
}

/// A section's claim in JSON, under the section's title, with how many of the section's lines a budget left out.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SectionClaim<'a> {
    section: &'a str,
    #[serde(flatten)]
    claim: &'a Claim,
    #[serde(skip_serializing_if = "is_zero")]
    omitted: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Mirror of Envelope used for zero-clone streaming budget measurement.
#[derive(serde::Serialize)]
struct EnvelopeView<'a, D: serde::Serialize> {
    title: &'a str,
    confidence: Option<Confidence>,
    caveats: Vec<String>,
    next: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    citations: Vec<Citation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    claims: Vec<SectionClaim<'a>>,
    data: D,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    omitted: Vec<Omitted>,
}

fn envelope_meta(
    packet: &Packet,
    surface: Surface,
    s: &Selection,
    extra_caveat: Option<&str>,
) -> (Vec<String>, Vec<String>, Vec<Citation>) {
    let kept = packet.caveats.len().min(s.meta.caveats);
    let mut caveats: Vec<String> = packet.caveats[..kept]
        .iter()
        .map(|c| clip_text(c, s.meta.chars))
        .collect();
    if kept < packet.caveats.len() {
        caveats.push(format!(
            "{} more caveats omitted by the budget",
            packet.caveats.len() - kept
        ));
    }
    caveats.extend(s.caveats.iter().cloned());
    if let Some(extra) = extra_caveat {
        caveats.push(extra.to_owned());
    }
    let mut next = unique_steps(&packet.next, surface);
    next.truncate(s.meta.next);
    let citations = s
        .shown(packet)
        .flat_map(|(sec, k)| sec.kept_citations(k))
        .collect();
    (caveats, next, citations)
}

fn envelope_claims<'a>(
    packet: &'a Packet,
    s: &Selection,
    lines: &Selection,
) -> Vec<SectionClaim<'a>> {
    if s.short {
        return Vec::new();
    }
    s.shown(packet)
        .zip(lines.shown(packet))
        .filter(|((_, k), _)| !k.is_empty())
        .filter_map(|((sec, _), (_, d))| {
            sec.claim.as_ref().map(|claim| SectionClaim {
                section: &sec.title,
                claim,
                omitted: sec.lines.len() - d.len(),
            })
        })
        .collect()
}

/// Measures the serialized JSON token count of a selection without cloning packet.data or allocating a JSON String.
fn measure_selected(
    packet: &Packet,
    surface: Surface,
    s: &Selection,
    lines: &Selection,
    extra_caveat: Option<&str>,
    withhold: bool,
) -> usize {
    let (caveats, next, citations) = envelope_meta(packet, surface, s, extra_caveat);
    let confidence = confidence_of(&packet.evidence);
    if withhold || s.short {
        let view = EnvelopeView {
            title: &packet.title,
            confidence,
            caveats,
            next,
            citations,
            claims: Vec::new(),
            data: &Value::Null,
            omitted: Vec::new(),
        };
        return json_tokens(&view, surface);
    }
    let (gone, omitted) = projection_plan(packet, lines);
    let claims = envelope_claims(packet, s, lines);
    let view = EnvelopeView {
        title: &packet.title,
        confidence,
        caveats,
        next,
        citations,
        claims,
        data: ProjectedValue {
            value: &packet.data,
            gone: &gone,
            depth: 0,
        },
        omitted,
    };
    json_tokens(&view, surface)
}

/// The envelope of what a selection keeps: its caveats and Next lines, the citations of the source lines it keeps, the
/// claims of the sections it keeps lines of, and the data the lines of lines (s or fewer) show (projected); a claim
/// counts its section's lines whose data is left out.
fn selected<'a>(
    packet: &'a Packet,
    surface: Surface,
    s: &Selection,
    lines: &Selection,
) -> Envelope<'a> {
    let (caveats, next, citations) = envelope_meta(packet, surface, s, None);
    // without a section's required lines the answer is insufficient: no data or claim stands in for what they hold
    let (data, omitted) = if s.short {
        (std::borrow::Cow::Owned(Value::Null), Vec::new())
    } else {
        projected(packet, lines)
    };
    Envelope {
        title: packet.title.clone(),
        confidence: confidence_of(&packet.evidence),
        caveats,
        next,
        citations,
        claims: envelope_claims(packet, s, lines),
        data,
        omitted,
    }
}

/// Envelope with data and claims withheld (avoids computing projected() only to discard it).
fn selected_withheld<'a>(
    packet: &'a Packet,
    surface: Surface,
    s: &Selection,
    caveat: &str,
) -> Envelope<'a> {
    let (caveats, next, citations) = envelope_meta(packet, surface, s, Some(caveat));
    Envelope {
        title: packet.title.clone(),
        confidence: confidence_of(&packet.evidence),
        caveats,
        next,
        citations,
        claims: Vec::new(),
        data: std::borrow::Cow::Owned(Value::Null),
        omitted: Vec::new(),
    }
}

/// The JSON a surface sends, compact: MCP's structuredContent, and the CLI's (with a final newline) when the indented
/// form does not fit its budget. A budget measures this form, so it is spent on evidence, not indentation.
fn serialized(e: &Envelope, surface: Surface) -> String {
    let compact = serde_json::to_string(e).expect("packet is JSON");
    match surface {
        Surface::Mcp => compact,
        Surface::Cli => format!("{compact}\n"),
    }
}

/// The JSON text a surface sends: the envelope of the packet under the budget. The CLI prints it indented with a final
/// newline when that fits the budget (always without one), else compact as the budget measured it.
pub fn render_json(packet: &Packet, surface: Surface, budget: Option<usize>) -> String {
    let e = envelope(packet, surface, budget);
    if surface == Surface::Cli {
        let pretty = format!(
            "{}\n",
            serde_json::to_string_pretty(&e).expect("packet is JSON")
        );
        if budget.is_none_or(|b| estimate_tokens(&pretty) <= b) {
            return pretty;
        }
    }
    serialized(&e, surface)
}

/// JSON rendering: the structured data with the packet's confidence, caveats, Next commands, citations and claims.
/// With a budget (tokens of the JSON as the surface serializes it, see serialized; at least MIN_BUDGET) the envelope
/// always fits. It keeps what the text keeps (select), with the data those lines show (projected): an element of the
/// data goes whole or not at all, with its lines, and the elements left out are counted per array (omitted). When that
/// does not fit it selects again for the JSON alone: the same order (required lines, then the preferred), fewer
/// optional lines and their elements, so citations, claims and data always cover the same lines. When even data bound
/// to no line does not fit, the data and the claims are withheld and the answer says it is insufficient; at last the
/// title is cut.
pub fn envelope<'a>(packet: &'a Packet, surface: Surface, budget: Option<usize>) -> Envelope<'a> {
    use std::borrow::Cow;
    let whole = Selection::new(packet, usize::MAX, &BTreeSet::new(), META_STEPS[0]);
    let full = selected(packet, surface, &whole, &whole);
    let Some(budget) = budget else {
        return full;
    };
    assert!(budget >= MIN_BUDGET, "a budget is at least {MIN_BUDGET}");
    let fits = |e: &Envelope| json_tokens(e, surface) <= budget;
    if fits(&full) {
        return full;
    }
    let withheld_caveat = format!(
        "insufficient: data and claims withheld by the budget of {budget} tokens; see the text or raise it"
    );
    let withheld = |s: &Selection| selected_withheld(packet, surface, s, &withheld_caveat);
    let compacted = format!(
        "structured data compacted to fit a budget of {budget} tokens: elements of optional lines left out whole, counted in omitted; narrow the target or raise the budget for more"
    );
    // the data of fewer of the optional lines kept: the preferred first (an effect, a guard), the required always
    let narrowed = |s: &Selection, optional: usize| {
        let mut d = s.clone();
        for (k, sec) in d.kept.iter_mut().zip(&packet.sections) {
            if let Some(k) = k {
                let allow = sec.kept(optional);
                k.retain(|i| allow.binary_search(i).is_ok());
            }
        }
        d
    };
    let text = |s: &Selection| estimate_tokens(&text_of(packet, surface, s));
    if let Ok(s) = select(packet, budget, &text) {
        if measure_selected(packet, surface, &s, &s, None, false) <= budget {
            return selected(packet, surface, &s, &s);
        }
        for optional in LINE_STEPS.into_iter().chain([0]) {
            let n = narrowed(&s, optional);
            if measure_selected(packet, surface, &s, &n, Some(&compacted), false) <= budget {
                let mut e = selected(packet, surface, &s, &n);
                e.caveats.push(compacted);
                return e;
            }
        }
        // the JSON cites what the text shows: before it cites less, it withholds the data and says so
        if measure_selected(packet, surface, &s, &s, Some(&withheld_caveat), true) <= budget {
            return withheld(&s);
        }
    }
    // the text's lines do not fit the JSON even without data: it selects again for itself (the same order), fewer
    // lines with their data, else without; a section with required lines is left out only when neither holds it
    let alone = select(packet, budget, &|s: &Selection| {
        measure_selected(packet, surface, s, s, None, false)
    });
    if let Ok(s) = &alone
        && !s.short
    {
        return selected(packet, surface, s, s);
    }
    let bare_data = select(packet, budget, &|s: &Selection| {
        measure_selected(packet, surface, s, s, Some(&withheld_caveat), true)
    });
    match (alone, bare_data) {
        (_, Ok(s)) if !s.short => return withheld(&s),
        (Ok(s), _) => return selected(packet, surface, &s, &s),
        (_, Ok(s)) => return withheld(&s),
        _ => {}
    }
    let mut bare = Envelope {
        caveats: vec![format!(
            "insufficient: budget of {budget} tokens too small for the structured data; see the text or raise the budget"
        )],
        next: vec![],
        citations: vec![],
        claims: vec![],
        data: Cow::Owned(Value::Null),
        omitted: vec![],
        ..full
    };
    if fits(&bare) {
        return bare;
    }
    bare.caveats = vec![format!("insufficient: budget {budget}")];
    if fits(&bare) {
        return bare;
    }
    let last = if fits(&Envelope {
        title: String::new(),
        ..bare.clone()
    }) || bare.confidence.is_none()
    {
        bare
    } else {
        let mut b = bare;
        if let Some(c) = &mut b.confidence {
            c.sources = Vec::new();
        }
        b
    };
    let titled = |n: usize| Envelope {
        title: if n == 0 {
            String::new()
        } else {
            format!("{}...", cut_at(&packet.title, n))
        },
        ..last.clone()
    };
    let (mut lo, mut hi) = (0usize, js::utf16_len(&packet.title));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(&titled(mid)) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    titled(lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Value {
        Value::str(v)
    }

    fn packet() -> Packet {
        let lines = |p: &str, c: &str| {
            (0..60)
                .map(|i| format!("{p}{i} {}", c.repeat(40)))
                .collect::<Vec<_>>()
        };
        Packet {
            title: "t".into(),
            sections: vec![
                Section {
                    title: "A".into(),
                    lines: lines("a", "x"),
                    priority: -1,
                    essential: false,
                    citations: Vec::new(),
                    claim: None,
                    ..Section::default()
                },
                Section {
                    title: "B".into(),
                    lines: lines("b", "y"),
                    priority: 1,
                    essential: false,
                    citations: Vec::new(),
                    claim: None,
                    ..Section::default()
                },
                Section::new("C", vec!["c0".into()]),
            ],
            evidence: vec![
                EvidenceSource::new("ast", 1.0),
                EvidenceSource::new("type", 0.8),
            ],
            caveats: vec!["static".into()],
            next: vec![
                NextStep::new("context", vec![("target", s("src/a.ts:f"))]),
                NextStep::new("context", vec![("target", s("src/a.ts:f"))]),
                NextStep::new(
                    "slice",
                    vec![
                        ("target", s("src/a b.ts:g")),
                        ("mode", s("forward")),
                        ("effects", Value::Bool(true)),
                    ],
                ),
            ],
            data: obj(vec![("n", Value::Number(1.0))]),
        }
    }

    fn tokens(t: &str) -> usize {
        estimate_tokens(t)
    }

    #[test]
    fn confidence_label_comes_from_the_weakest_provenance() {
        assert!(confidence_of(&[]).is_none());
        let c = confidence_of(&[
            EvidenceSource::new("type", 1.0),
            EvidenceSource::new("ast", 0.95),
        ])
        .unwrap();
        assert_eq!(
            (c.label, c.sources, c.min),
            ("high", vec!["ast".to_string(), "type".to_string()], 0.95)
        );
        assert_eq!(confidence_of(&packet().evidence).unwrap().label, "medium");
        assert_eq!(
            confidence_of(&[EvidenceSource::new("ast", 0.3)])
                .unwrap()
                .label,
            "low"
        );
    }

    #[test]
    fn next_lines_are_exact_deduplicated_commands_for_each_surface() {
        let text = render_text(&packet(), Surface::Cli, None);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            &lines[lines.len() - 3..],
            [
                "Next:",
                "  skim context src/a.ts:f",
                "  skim slice 'src/a b.ts:g' --forward --effects"
            ]
        );
        let callers = NextStep::new(
            "callers",
            vec![("target", s("src/a.ts:f")), ("depth", Value::Number(3.0))],
        );
        assert_eq!(
            render_step(&callers, Surface::Mcp).as_deref(),
            Some(r#"skim_trace {"mode":"callers","target":"src/a.ts:f","depth":3}"#)
        );
        assert_eq!(
            render_step(&NextStep::new("index", vec![]), Surface::Mcp),
            None
        );
    }

    #[test]
    fn a_budget_compacts_deterministically() {
        let p = packet();
        assert_eq!(
            render_text(&p, Surface::Cli, Some(100_000)),
            render_text(&p, Surface::Cli, None)
        );
        let mid = render_text(&p, Surface::Cli, Some(700));
        assert!(tokens(&mid) <= 700);
        assert!(mid.contains("caveat: output compacted to fit a budget of 700 tokens"));
        assert!(mid.contains("## A"));
        assert!(crate::re!(r"\.\.\. \d+ lines omitted").test(&mid));
        assert_eq!(render_text(&p, Surface::Cli, Some(700)), mid);
        let tiny = render_text(&p, Surface::Cli, Some(90));
        assert!(tokens(&tiny) <= 90);
        assert!(!tiny.contains("## A") && tiny.contains("## B") && tiny.contains("## C"));
        assert!(
            tiny.contains("... 1 sections omitted") && tiny.contains("skim context src/a.ts:f")
        );
        let minimal = render_text(&p, Surface::Cli, Some(85));
        assert!(minimal.contains("## B") && !minimal.contains("## C"));
    }

    fn cited_packet() -> Packet {
        let lines: Vec<String> = (1..=80)
            .map(|i| format!("  step({i}); // ü{}", "x".repeat(30)))
            .collect();
        let c = Citation::new(
            "src/a.ts",
            11,
            lines,
            Basis::Read {
                source_hash: "h".into(),
            },
        );
        Packet {
            sections: vec![
                Section::new("Symbol", vec!["src/a.ts:f lines 11-90".into()]).require([0]),
                Section::cited("Source src/a.ts:11-90", c, Citation::numbered)
                    .require([40, 41, 40]),
                Section::new(
                    "Notes",
                    (0..40)
                        .map(|i| format!("note {i} {}", "n".repeat(40)))
                        .collect(),
                ),
            ],
            next: vec![],
            ..packet()
        }
    }

    #[test]
    fn required_lines_in_the_middle_outlast_every_optional_line_in_text_and_json() {
        let p = cited_packet();
        assert_eq!(p.sections[1].required, [40, 41]);
        for budget in [150usize, 200, 300, 700] {
            for surface in [Surface::Cli, Surface::Mcp] {
                let text = render_text(&p, surface, Some(budget));
                let json = envelope(&p, surface, Some(budget));
                assert!(tokens(&text) <= budget, "{budget}");
                assert!(
                    tokens(&render_json(&p, surface, Some(budget))) <= budget,
                    "{budget}"
                );
                assert!(!text.contains("insufficient"), "{budget}: {text}");
                assert!(
                    text.contains("51|   step(41);") && text.contains("52|   step(42);"),
                    "{budget}: {text}"
                );
                assert!(text.contains("src/a.ts:f lines 11-90"));
                // the JSON holds the required source lines and no line the text does not show, one citation per run
                let shown: Vec<String> = text
                    .lines()
                    .filter(|l| {
                        l.split_once("| ")
                            .is_some_and(|(n, _)| n.parse::<usize>().is_ok())
                    })
                    .map(str::to_string)
                    .collect();
                let cited: Vec<String> = json.citations.iter().flat_map(|c| c.numbered()).collect();
                assert!(
                    cited.iter().all(|l| shown.contains(l)),
                    "{budget}: {cited:?}"
                );
                assert!(cited.iter().any(|l| l.starts_with("51| ")), "{budget}");
                assert!(cited.iter().any(|l| l.starts_with("52| ")), "{budget}");
                assert!(
                    json.citations
                        .iter()
                        .all(|c| c.end == c.start + c.lines.len() - 1)
                );
            }
        }
        // omitted runs are counted around the kept lines, with the range and the command that shows it: kept and
        // omitted lines cover the source exactly once, in order
        for (surface, show) in [
            (Surface::Cli, "skim show src/a.ts:"),
            (Surface::Mcp, "skim_show {\"targets\":\"src/a.ts:"),
        ] {
            for budget in (150..=700).step_by(50) {
                let text = render_text(&p, surface, Some(budget));
                let mut next = 11;
                for l in text
                    .lines()
                    .skip_while(|l| !l.starts_with("## Source"))
                    .skip(1)
                    .take_while(|l| !l.is_empty())
                {
                    if let Some(rest) = l.strip_prefix("... ") {
                        let (n, range) = rest.split_once(" lines omitted (").expect(l);
                        let (range, cmd) = range.split_once("): ").expect(l);
                        let (a, z) = range.split_once('-').expect(l);
                        let (n, a, z): (usize, usize, usize) =
                            (n.parse().unwrap(), a.parse().unwrap(), z.parse().unwrap());
                        assert_eq!((a, n), (next, z - a + 1), "{l}");
                        assert!(
                            cmd.starts_with(show) && cmd.contains(&format!("{a}-{z}")),
                            "{l}"
                        );
                        next = z + 1;
                    } else {
                        let (n, _) = l.split_once("| ").expect(l);
                        assert_eq!(n.parse::<usize>().unwrap(), next, "{l}");
                        next += 1;
                    }
                }
                assert_eq!(next, 91, "{budget}: {text}");
            }
        }
    }

    #[test]
    fn a_budget_that_cannot_hold_the_required_lines_says_insufficient() {
        let p = cited_packet();
        for budget in [MIN_BUDGET, 60, 90] {
            let text = render_text(&p, Surface::Cli, Some(budget));
            assert!(tokens(&text) <= budget);
            assert!(text.contains("insufficient"), "{budget}: {text}");
            assert!(!text.contains("51|"), "{budget}: {text}");
            let json = envelope(&p, Surface::Cli, Some(budget));
            assert!(tokens(&render_json(&p, Surface::Cli, Some(budget))) <= budget);
            assert!(
                json.caveats.iter().any(|c| c.contains("insufficient")),
                "{budget}: {json:?}"
            );
            assert!(json.citations.is_empty());
        }
        // at every budget: either the required lines are there, or the answer says it is insufficient; and a section
        // with required lines is never left out while one without is shown
        for budget in MIN_BUDGET..=400 {
            for surface in [Surface::Cli, Surface::Mcp] {
                assert!(tokens(&render_text(&p, surface, Some(budget))) <= budget);
                assert!(tokens(&render_json(&p, surface, Some(budget))) <= budget);
            }
            let text = render_text(&p, Surface::Cli, Some(budget));
            let whole =
                text.contains("51|") && text.contains("52|") && text.contains("lines 11-90");
            assert_ne!(whole, text.contains("insufficient"), "{budget}: {text}");
            if text.contains("## Notes") {
                assert!(
                    text.contains("## Source") && text.contains("## Symbol"),
                    "{budget}: {text}"
                );
            }
        }
    }

    #[test]
    fn a_claim_line_is_required_and_its_indexes_follow_it() {
        let s = Section::new(
            "Callers (0)",
            vec!["none in the project".into(), "more".into()],
        )
        .require([0])
        .claim(Claim::unless(vec!["gap".into()], Support::Inconclusive));
        assert_eq!(s.lines[0], "status: inconclusive: gap");
        assert_eq!(s.required, [0, 1]);
        let ok = Section::new("Path", vec!["a".into()])
            .require([0])
            .claim(Claim::unless(vec![], Support::Partial));
        assert_eq!((ok.lines.len(), ok.required.as_slice()), (1, &[0][..]));
    }

    #[test]
    fn any_budget_from_50_tokens_bounds_text_and_envelope() {
        let mut heavy = packet();
        heavy.title = format!("t {}", "é".repeat(300));
        heavy.caveats = (0..12)
            .map(|i| format!("caveat {i} {}", "z".repeat(400)))
            .collect();
        heavy.next = (0..10)
            .map(|i| {
                NextStep::new(
                    "context",
                    vec![(
                        "target",
                        Value::String(format!("src/f{i}.ts:{}", "n".repeat(120))),
                    )],
                )
            })
            .collect();
        heavy.data = obj(vec![(
            "items",
            Value::Array(
                (0..60)
                    .map(|i| Value::String(format!("item {i} {}", "d".repeat(300))))
                    .collect(),
            ),
        )]);
        heavy.sections[0] = std::mem::take(&mut heavy.sections[0]).items(&["items"], 0, 0..60);
        for surface in [Surface::Cli, Surface::Mcp] {
            for budget in [50usize, 51, 64, 90, 150, 300, 700, 2000] {
                let text = render_text(&heavy, surface, Some(budget));
                let json = envelope(&heavy, surface, Some(budget));
                assert!(tokens(&text) <= budget, "{surface:?} {budget} text");
                assert!(
                    tokens(&render_json(&heavy, surface, Some(budget))) <= budget,
                    "{surface:?} {budget} json"
                );
                assert_eq!(text, render_text(&heavy, surface, Some(budget)));
                assert_eq!(json, envelope(&heavy, surface, Some(budget)));
                assert!(text.starts_with("# t"));
                assert!(
                    json.caveats.iter().any(|c| c.contains(&budget.to_string())),
                    "{budget}"
                );
            }
        }
        let mid = render_text(&heavy, Surface::Cli, Some(700));
        assert!(
            mid.contains("caveat: output compacted to fit a budget of 700 tokens")
                && mid.contains("## B")
        );
        let roomy = envelope(&heavy, Surface::Mcp, Some(2000));
        let value = serde_json::to_value(&roomy).unwrap();
        let o = value.as_object().unwrap();
        assert_eq!(o.get("title").unwrap().as_str(), Some(heavy.title.as_str()));
        assert!(
            !o.get("data")
                .unwrap()
                .as_object()
                .unwrap()
                .get("items")
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    /// A packet whose data has rows bound to the lines of section R (each row with a nested list bound to the lines
    /// under it) and a row of section S bound to S as a whole.
    fn bound_packet() -> Packet {
        let mut lines = Vec::new();
        let mut items = Vec::new();
        let mut rows = Vec::new();
        for r in 0..6 {
            items.push((Some(lines.len()), Item::new(&["rows"], r)));
            lines.push(format!("row {r} {}", "r".repeat(60)));
            let mut parts = Vec::new();
            for p in 0..3 {
                items.push((
                    Some(lines.len()),
                    Item::new(&["rows", &r.to_string(), "parts"], p),
                ));
                lines.push(format!("  part {r}.{p} {}", "p".repeat(60)));
                parts.push(s(&format!("{r}.{p} {}", "v".repeat(60))));
            }
            rows.push(obj(vec![
                ("name", s(&format!("row {r}"))),
                ("parts", Value::Array(parts)),
            ]));
        }
        let r = Section {
            title: "R".into(),
            lines,
            items,
            ..Section::default()
        }
        .require([6])
        .prefer([vec![16, 17]])
        .claim(Claim::unless(vec!["gap".into()], Support::Partial));
        let s_sec = Section {
            priority: -5,
            ..Section::new("S", vec![format!("s {}", "s".repeat(200))])
        }
        .whole(Item::new(&["other"], 0));
        Packet {
            sections: vec![r, s_sec],
            next: vec![],
            data: obj(vec![
                ("rows", Value::Array(rows)),
                ("other", Value::Array(vec![s("o")])),
                ("free", s("kept whole")),
            ]),
            ..packet()
        }
    }

    #[test]
    fn the_data_keeps_whole_elements_of_the_lines_kept_and_counts_the_rest() {
        let p = bound_packet();
        assert_eq!(
            envelope(&p, Surface::Mcp, None).data.as_ref(),
            &p.data,
            "unbudgeted data is whole"
        );
        let mut seen_partial = false;
        for budget in (MIN_BUDGET..=700).step_by(10) {
            let e = envelope(&p, Surface::Mcp, Some(budget));
            assert!(tokens(&serialized(&e, Surface::Mcp)) <= budget, "{budget}");
            let v = serde_json::to_value(&e).unwrap();
            if v["data"].is_null() {
                assert!(
                    e.caveats.iter().any(|c| c.contains("insufficient")),
                    "{budget}: {v}"
                );
                assert!(e.claims.is_empty(), "{budget}");
                continue;
            }
            let rows = v["data"]["rows"].as_array().unwrap();
            // the required line shows part 1.1: it keeps that part and the row holding it, whole
            let row1 = rows.iter().find(|r| r["name"] == "row 1");
            let has = |r: &serde_json::Value, part: &str| {
                r["parts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|x| x.as_str().unwrap().starts_with(part))
            };
            assert!(row1.is_some_and(|r| has(r, "1.1 ")), "{budget}: {v}");
            // the preferred group (row 4's line and part 4.0's) goes whole or not at all
            if let Some(r4) = rows.iter().find(|r| r["name"] == "row 4") {
                assert!(has(r4, "4.0 "), "{budget}: {v}");
            }
            // every element is whole or counted: the omitted counts are the elements left out, at their pointers
            let omitted = |at: &str| {
                v["omitted"]
                    .as_array()
                    .map(|o| {
                        o.iter()
                            .filter(|x| x["at"] == at)
                            .map(|x| x["items"].as_u64().unwrap() as usize)
                            .sum::<usize>()
                    })
                    .unwrap_or(0)
            };
            assert_eq!(rows.len() + omitted("/rows"), 6, "{budget}: {v}");
            for (i, r) in rows.iter().enumerate() {
                let n = r["parts"].as_array().unwrap().len();
                assert_eq!(n + omitted(&format!("/rows/{i}/parts")), 3, "{budget}: {v}");
                seen_partial |= n < 3;
            }
            assert_eq!(v["data"]["free"], "kept whole");
            assert_eq!(
                v["data"]["other"].as_array().unwrap().len() + omitted("/other"),
                1
            );
            assert_eq!(v["claims"][0]["status"], "partial", "{budget}: {v}");
        }
        assert!(seen_partial, "some budget keeps part of a row's list");
    }

    #[test]
    fn a_preferred_group_is_kept_whole_before_the_first_optional_lines() {
        let p = bound_packet();
        let r = &p.sections[0];
        assert_eq!(r.required, [0, 7]);
        assert_eq!(r.preferred, [vec![17, 18]]);
        assert_eq!(r.kept(0), [0, 7]);
        // no optional line goes before the preferred group that does not fit
        assert_eq!(r.kept(1), [0, 7]);
        assert_eq!(r.kept(2), [0, 7, 17, 18]);
        assert_eq!(r.kept(3), [0, 1, 7, 17, 18]);
        // without required lines, the first preferred group is the least kept; a later group never goes first
        let two = Section::new("G", (0..6).map(|i| i.to_string()).collect())
            .prefer([vec![3, 4], vec![5]]);
        assert_eq!(two.kept(0), [3, 4]);
        assert_eq!(two.kept(2), [3, 4]);
        assert_eq!(two.kept(3), [3, 4, 5]);
        assert_eq!(two.kept(4), [0, 3, 4, 5]);
    }

    #[test]
    fn without_its_required_lines_the_answer_withholds_data_and_claims() {
        let p = bound_packet();
        for budget in MIN_BUDGET..=120 {
            let text = render_text(&p, Surface::Cli, Some(budget));
            let e = envelope(&p, Surface::Cli, Some(budget));
            if text.contains("insufficient") && !text.contains("## R") {
                let v = serde_json::to_value(&e).unwrap();
                assert!(v["data"].is_null(), "{budget}: {v}");
                assert!(e.claims.is_empty(), "{budget}: {v}");
            }
        }
    }

    #[test]
    fn the_json_envelope_carries_data_confidence_caveats_and_next() {
        let want = r#"{"title":"t","confidence":{"label":"medium","sources":["ast","type"],"min":0.8},"caveats":["static"],"next":["skim context src/a.ts:f","skim slice 'src/a b.ts:g' --forward --effects"],"data":{"n":1}}"#;
        assert_eq!(
            serde_json::to_string(&envelope(&packet(), Surface::Cli, None)).unwrap(),
            want
        );
    }

    #[test]
    fn remove_and_projected_ignore_mismatched_json_pointers_without_panicking() {
        let mut p = bound_packet();
        // Bind lines to missing keys, non-array fields, and out-of-bounds nested array indexes
        p.sections[0].items.push((
            Some(0),
            Item {
                array: vec!["missing_key".into()],
                index: 0,
            },
        ));
        p.sections[0].items.push((
            Some(1),
            Item {
                array: vec!["items".into(), "999".into(), "nested".into()],
                index: 0,
            },
        ));
        p.sections[0].items.push((
            Some(2),
            Item {
                array: vec!["items".into(), "not_an_index".into()],
                index: 0,
            },
        ));
        // Compacting under tight budgets must never panic and must still obey the budget contract
        for budget in [MIN_BUDGET, 80, 120, 180] {
            let e = envelope(&p, Surface::Mcp, Some(budget));
            let json = serialized(&e, Surface::Mcp);
            assert!(
                tokens(&json) <= budget,
                "budget {budget} exceeded: {}",
                tokens(&json)
            );
        }
        // Direct remove() on non-matching paths returns 0 without panicking
        let mut v = obj(vec![("a", Value::Number(1.0))]);
        let gone: BTreeSet<usize> = [0].into_iter().collect();
        assert_eq!(remove(&mut v, &["missing".into()], &gone), 0);
        assert_eq!(remove(&mut v, &["a".into()], &gone), 0);
        assert_eq!(remove(&mut v, &["a".into(), "0".into()], &gone), 0);
    }

    #[test]
    fn streaming_token_measurement_matches_serialized_json_with_unicode() {
        let mut p = bound_packet();
        p.title = "Lãi suất 😀 kiểm tra".into();
        p.data = obj(vec![(
            "items",
            Value::Array(
                (0..10)
                    .map(|i| {
                        obj(vec![
                            ("n", Value::Number(i as f64)),
                            ("t", s("😀 tiếng Việt")),
                        ])
                    })
                    .collect(),
            ),
        )]);
        let whole = Selection::new(&p, 3, &BTreeSet::new(), META_STEPS[0]);
        let e = selected(&p, Surface::Cli, &whole, &whole);
        assert_eq!(
            measure_selected(&p, Surface::Cli, &whole, &whole, None, false),
            estimate_tokens(&serialized(&e, Surface::Cli))
        );
        assert_eq!(
            measure_selected(&p, Surface::Mcp, &whole, &whole, None, false),
            estimate_tokens(&serialized(&e, Surface::Mcp))
        );
    }

    #[test]
    fn to_fixed_matches_javascript() {
        assert_eq!(js::to_fixed(0.95, 2), "0.95");
        assert_eq!(js::to_fixed(0.8, 2), "0.80");
        assert_eq!(js::to_fixed(1.005, 2), "1.00");
        assert_eq!(js::to_fixed(2.5, 0), "3");
        assert_eq!(js::to_fixed(9.995, 2), "9.99");
        assert_eq!(js::to_fixed(99.999, 2), "100.00");
        assert_eq!(js::to_fixed(-1.5, 0), "-2");
    }
}
