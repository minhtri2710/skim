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

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub title: String,
    /// Most important lines first: compaction keeps a prefix of every section.
    pub lines: Vec<String>,
    /// Under a tight budget, sections with lower priority are dropped first (default 0; ties drop later sections first).
    pub priority: i64,
    /// What the answer is about (the symbol, the names to choose from): never replaced by a reference to an earlier answer.
    pub essential: bool,
}

impl Section {
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Section {
            title: title.into(),
            lines,
            priority: 0,
            essential: false,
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
const MAX_NEXT: usize = 6;
const LINE_STEPS: [usize; 6] = [40, 20, 10, 5, 3, 1];

pub fn estimate_tokens(text: &str) -> usize {
    js::utf16_len(text).div_ceil(4)
}

pub struct Confidence {
    /// high: every fact >= 0.95; medium: >= 0.7; low otherwise.
    pub label: &'static str,
    pub sources: Vec<String>,
    pub min: f64,
}

impl Confidence {
    fn to_js(&self) -> Value {
        obj(vec![
            ("label", Value::str(self.label)),
            (
                "sources",
                Value::Array(self.sources.iter().cloned().map(Value::String).collect()),
            ),
            ("min", Value::Number(self.min)),
        ])
    }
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
        "index" | "guide" | "compare" => return None,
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

struct Layout<'a> {
    /// Lines kept per section; usize::MAX keeps all.
    per_section: usize,
    /// Indexes of the sections dropped; summarized in one line.
    dropped: &'a BTreeSet<usize>,
    meta: Meta,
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

fn layout(packet: &Packet, surface: Surface, l: &Layout, extra_caveats: &[String]) -> String {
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
    for caveat in extra_caveats {
        out.push(format!("caveat: {caveat}"));
    }
    let shown: Vec<&Section> = packet
        .sections
        .iter()
        .enumerate()
        .filter(|(i, _)| !l.dropped.contains(i))
        .map(|(_, s)| s)
        .collect();
    for s in &shown {
        out.push(String::new());
        out.push(format!("## {}", s.title));
        let keep = s.lines.len().min(l.per_section);
        out.extend(s.lines[..keep].iter().cloned());
        if keep < s.lines.len() {
            out.push(format!("... {} lines omitted", s.lines.len() - keep));
        }
    }
    if shown.len() < packet.sections.len() {
        out.push(String::new());
        out.push(format!(
            "... {} sections omitted",
            packet.sections.len() - shown.len()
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

/// Text rendering. With a budget (in tokens, estimated as chars/4) the packet is compacted deterministically and always
/// fits: first every section is cut to a shrinking prefix, then sections are dropped by priority down to the most
/// important one; only when that one line does not fit beside them are the caveats and Next lines cut too, and the
/// sections tried again. A caveat records the compaction; a budget too small for any of it cuts the text, with a marker.
pub fn render_text(packet: &Packet, surface: Surface, budget: Option<usize>) -> String {
    let none = BTreeSet::new();
    let full = layout(
        packet,
        surface,
        &Layout {
            per_section: usize::MAX,
            dropped: &none,
            meta: META_STEPS[0],
        },
        &[],
    );
    let Some(budget) = budget else { return full };
    if estimate_tokens(&full) <= budget {
        return full;
    }
    let caveat = [format!(
        "output compacted to fit a budget of {budget} tokens; narrow the target or raise the budget for more"
    )];
    let fits = |text: &str| estimate_tokens(text) <= budget;
    let mut order: Vec<(usize, i64)> = packet
        .sections
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.priority))
        .collect();
    order.sort_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)));
    let drop_order: Vec<usize> = order.into_iter().map(|d| d.0).collect();
    let dropped_first =
        |k: usize| -> BTreeSet<usize> { drop_order.iter().take(k).copied().collect() };
    for meta in META_STEPS {
        for per_section in LINE_STEPS {
            let text = layout(
                packet,
                surface,
                &Layout {
                    per_section,
                    dropped: &none,
                    meta,
                },
                &caveat,
            );
            if fits(&text) {
                return text;
            }
        }
        // each dropped section shortens the text, so the fewest drops that fit are found by bisection
        let (mut lo, mut hi) = (1usize, drop_order.len().saturating_sub(1));
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if fits(&layout(
                packet,
                surface,
                &Layout {
                    per_section: 1,
                    dropped: &dropped_first(mid),
                    meta,
                },
                &caveat,
            )) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let text = layout(
            packet,
            surface,
            &Layout {
                per_section: 1,
                dropped: &dropped_first(hi),
                meta,
            },
            &caveat,
        );
        if fits(&text) {
            return text;
        }
    }
    let bare = layout(
        packet,
        surface,
        &Layout {
            per_section: 0,
            dropped: &dropped_first(drop_order.len()),
            meta: META_STEPS[META_STEPS.len() - 1],
        },
        &caveat,
    );
    if fits(&bare) {
        return bare;
    }
    let marker = format!("\n... cut to the budget of {budget} tokens");
    let room = budget * 4;
    if room > js::utf16_len(&marker) {
        format!("{}{marker}", cut_at(&bare, room - js::utf16_len(&marker)))
    } else {
        cut_at(&bare, room)
    }
}

/// Arrays cut to their first cap items and strings to cap * 50 characters, recursively.
fn cut_data(v: &Value, cap: usize) -> Value {
    match v {
        Value::String(s) => {
            if js::utf16_len(s) > cap * 50 {
                Value::String(format!("{}...", cut_at(s, cap * 50)))
            } else {
                v.clone()
            }
        }
        Value::Array(a) => Value::Array(a.iter().take(cap).map(|x| cut_data(x, cap)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k, cut_data(x, cap))).collect()),
        _ => v.clone(),
    }
}

#[derive(Clone)]
struct Envelope {
    title: String,
    confidence: Option<Confidence>,
    caveats: Vec<String>,
    next: Vec<String>,
    data: Value,
}

impl Clone for Confidence {
    fn clone(&self) -> Self {
        Confidence {
            label: self.label,
            sources: self.sources.clone(),
            min: self.min,
        }
    }
}

impl Envelope {
    fn to_js(&self) -> Value {
        obj(vec![
            ("title", Value::str(self.title.clone())),
            (
                "confidence",
                self.confidence
                    .as_ref()
                    .map_or(Value::Null, Confidence::to_js),
            ),
            (
                "caveats",
                Value::Array(self.caveats.iter().cloned().map(Value::String).collect()),
            ),
            (
                "next",
                Value::Array(self.next.iter().cloned().map(Value::String).collect()),
            ),
            ("data", self.data.clone()),
        ])
    }
}

/// JSON rendering: the structured data with the packet's confidence, caveats and Next commands. With a budget (tokens,
/// chars/4 of the JSON) the envelope always fits, compacted deterministically: every array of the data is cut to a
/// shrinking prefix (and long strings with it); then the packet's own caveats are left to the text and the Next commands
/// cut to the first few; then the data is left out (null) and the title cut. A caveat records the cut.
pub fn envelope(packet: &Packet, surface: Surface, budget: Option<usize>) -> Value {
    let full = Envelope {
        title: packet.title.clone(),
        confidence: confidence_of(&packet.evidence),
        caveats: packet.caveats.clone(),
        next: unique_steps(&packet.next, surface),
        data: packet.data.clone(),
    };
    let Some(budget) = budget else {
        return full.to_js();
    };
    let size = |e: &Envelope| js::utf16_len(&e.to_js().to_json()).div_ceil(4);
    let fits = |e: &Envelope| size(e) <= budget;
    if fits(&full) {
        return full.to_js();
    }
    let note = |cap: usize| {
        format!(
            "structured data compacted to fit a budget of {budget} tokens: arrays cut to their first {cap} items; narrow the target or raise the budget for more"
        )
    };
    let short = format!("{}; the other caveats are in the text", note(0));
    let empty = cut_data(&packet.data, 0);
    let mut steps: Vec<Envelope> = Vec::new();
    for cap in LINE_STEPS.iter().copied().chain([0]) {
        let mut caveats = packet.caveats.clone();
        caveats.push(note(cap));
        steps.push(Envelope {
            caveats,
            data: cut_data(&packet.data, cap),
            ..full.clone()
        });
    }
    for n in [MAX_NEXT, 3, 1, 0] {
        steps.push(Envelope {
            caveats: vec![short.clone()],
            next: full.next.iter().take(n).cloned().collect(),
            data: empty.clone(),
            ..full.clone()
        });
    }
    steps.push(Envelope { caveats: vec![format!("budget of {budget} tokens too small for the structured data; see the text or raise the budget")], next: vec![], data: Value::Null, ..full.clone() });
    steps.push(Envelope {
        caveats: vec![format!("budget {budget} too small")],
        next: vec![],
        data: Value::Null,
        ..full.clone()
    });
    if let Some(found) = steps.iter().find(|e| fits(e)) {
        return found.to_js();
    }
    // the title is what is left to cut (and, with every kind of evidence, the list of sources): the smallest
    // envelope keeps the longest prefix of the title that fits
    let bare = steps.last().expect("steps").clone();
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
    titled(lo).to_js()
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
                },
                Section {
                    title: "B".into(),
                    lines: lines("b", "y"),
                    priority: 1,
                    essential: false,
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
        let lines: Vec<&str> = text.split('\n').collect();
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
                (0..200)
                    .map(|i| Value::String(format!("item {i} {}", "d".repeat(300))))
                    .collect(),
            ),
        )]);
        for surface in [Surface::Cli, Surface::Mcp] {
            for budget in [50usize, 51, 64, 90, 150, 300, 700, 2000] {
                let text = render_text(&heavy, surface, Some(budget));
                let json = envelope(&heavy, surface, Some(budget));
                assert!(tokens(&text) <= budget, "{surface:?} {budget} text");
                assert!(
                    tokens(&json.to_json()) <= budget,
                    "{surface:?} {budget} json"
                );
                assert_eq!(text, render_text(&heavy, surface, Some(budget)));
                assert_eq!(json, envelope(&heavy, surface, Some(budget)));
                assert!(text.starts_with("# t"));
                let caveats = json
                    .as_object()
                    .unwrap()
                    .get("caveats")
                    .unwrap()
                    .as_array()
                    .unwrap();
                assert!(
                    caveats
                        .iter()
                        .any(|c| c.as_str().unwrap().contains(&budget.to_string())),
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
        let o = roomy.as_object().unwrap();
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

    #[test]
    fn the_json_envelope_carries_data_confidence_caveats_and_next() {
        let want = r#"{"title":"t","confidence":{"label":"medium","sources":["ast","type"],"min":0.8},"caveats":["static"],"next":["skim context src/a.ts:f","skim slice 'src/a b.ts:g' --forward --effects"],"data":{"n":1}}"#;
        assert_eq!(envelope(&packet(), Surface::Cli, None).to_json(), want);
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
