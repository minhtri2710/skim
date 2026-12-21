//! Taint values and matchers shared by the TS and tree-sitter analyzers (src/slice/taint-model.ts).

use std::rc::Rc;

use indexmap::IndexMap;

use skim_core::js;
use skim_core::jsre::JsRegex;
use skim_core::re;

/// How tainted data reached a point: the source expression and the assignments it went through.
#[derive(Clone, Debug, PartialEq)]
pub struct Trace {
    pub text: String,
    pub at: String,
    pub steps: Vec<String>,
}

/// Taint of a value: the rules whose sources reach it, each with the first trace found (insertion ordered).
pub type Taint = Rc<IndexMap<String, Rc<Trace>>>;

const MAX_STEPS: usize = 8;

pub fn empty() -> Taint {
    Rc::new(IndexMap::new())
}

/// A called expression, normalized across languages.
#[derive(Clone, Debug)]
pub struct CallInfo {
    pub chain: String,
    pub member: String,
    /// Package of the callee ("" for project code, "?" when unknown).
    pub module: String,
}

/// Matches a callee (or, for sources, an access chain).
#[derive(Clone, Debug, Default)]
pub struct Matcher {
    pub languages: Option<Vec<String>>,
    pub pattern: Option<JsRegex>,
    pub module: Option<JsRegex>,
    pub member: Option<JsRegex>,
}

#[derive(Clone, Debug)]
pub struct SourceMatcher {
    pub m: Matcher,
    pub rules: Vec<String>,
    /// The call fills these positional arguments with the input instead of returning it.
    pub fills: Option<Vec<usize>>,
    /// The call passes the input to the parameters of its block argument.
    pub block: bool,
}

#[derive(Clone, Debug)]
pub struct SanitizerMatcher {
    pub m: Matcher,
    pub rules: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct Argv {
    pub from: usize,
    pub spread: bool,
}

#[derive(Clone, Debug)]
pub struct SinkMatcher {
    pub m: Matcher,
    pub rule: String,
    /// Positional arguments that must not be tainted; None for every argument.
    pub args: Option<Vec<usize>>,
    pub argv: Option<Argv>,
    pub when: Option<JsRegex>,
    pub unless: Option<JsRegex>,
    pub fixed_origin_safe: bool,
    pub property: Option<JsRegex>,
    pub jsx_attribute: Option<JsRegex>,
}

#[derive(Clone, Debug)]
pub struct TaintRuleInfo {
    pub id: String,
    pub severity: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct ParamSource {
    pub languages: &'static [&'static str],
    pub decorator: JsRegex,
    pub rules: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CompiledTaint {
    pub rules: IndexMap<String, TaintRuleInfo>,
    pub sources: Vec<SourceMatcher>,
    pub sinks: Vec<SinkMatcher>,
    pub sanitizers: Vec<SanitizerMatcher>,
    pub param_sources: Vec<ParamSource>,
    pub membership_guard: Vec<String>,
    pub prefix_guard: Vec<String>,
}

/// One function on the way from the analyzed root to the sink; at is the call line, or the sink line for the last.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub file: String,
    pub fn_start: usize,
    pub at: usize,
}

#[derive(Clone, Debug)]
pub struct Sink {
    pub text: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Clone, Debug)]
pub struct TaintHit {
    pub rule: String,
    pub trace: Trace,
    pub sink: Sink,
    pub frames: Vec<Frame>,
    /// "type" (the TypeScript compiler) or "scope" (tree-sitter scopes).
    pub source: &'static str,
    pub confidence: f64,
}

pub fn applies(m: &Matcher, lang: &str) -> bool {
    m.languages
        .as_ref()
        .is_none_or(|ls| ls.iter().any(|l| l == lang))
}

pub fn matches_call(m: &Matcher, c: &CallInfo) -> bool {
    m.pattern.as_ref().is_none_or(|p| p.test(&c.chain))
        && m.module.as_ref().is_none_or(|p| p.test(&c.module))
        && m.member.as_ref().is_none_or(|p| p.test(&c.member))
}

/// The rules of all taints, each with the first trace in argument order.
pub fn union<'a>(ts: impl IntoIterator<Item = &'a Taint>) -> Taint {
    let mut out: IndexMap<String, Rc<Trace>> = IndexMap::new();
    for t in ts {
        for (rule, trace) in t.iter() {
            if !out.contains_key(rule) {
                out.insert(rule.clone(), trace.clone());
            }
        }
    }
    Rc::new(out)
}

pub fn without(t: &Taint, rules: &[String]) -> Taint {
    if rules.is_empty() || t.is_empty() {
        return t.clone();
    }
    let mut out = (**t).clone();
    for r in rules {
        out.shift_remove(r);
    }
    Rc::new(out)
}

/// The taint with one more step appended to each trace (bounded).
pub fn through(t: &Taint, step: &str) -> Taint {
    Rc::new(
        t.iter()
            .map(|(rule, trace)| {
                let next = if trace.steps.len() >= MAX_STEPS {
                    trace.clone()
                } else {
                    let mut steps = trace.steps.clone();
                    steps.push(step.to_string());
                    Rc::new(Trace {
                        text: trace.text.clone(),
                        at: trace.at.clone(),
                        steps,
                    })
                };
                (rule.clone(), next)
            })
            .collect(),
    )
}

fn taint_key(t: &Taint) -> String {
    let mut parts: Vec<String> = t.iter().map(|(r, tr)| format!("{r}@{}", tr.at)).collect();
    js::sort_strings(&mut parts);
    parts.join(",")
}

/// A value: the taint of the object as a whole, and of the properties written apart from it.
#[derive(Clone, Debug, Default)]
pub struct Val {
    pub taint: Taint,
    pub fields: Rc<IndexMap<String, Taint>>,
}

/// Result of a function summary, including mutations visible to the caller.
#[derive(Clone)]
pub struct Run {
    pub(super) ret: Val,
    pub(super) slf: Val,
}

impl<K> super::stmt::Access<K> {
    pub(super) fn read(&self, root: Val) -> Val {
        if self.path.is_empty() {
            root
        } else {
            at(&root, &self.path.join("."))
        }
    }

    pub(super) fn write(&self, root: &Val, value: &Val, merge: bool) -> Val {
        if self.path.is_empty() {
            return if merge {
                join_vals(&[root, value])
            } else {
                value.clone()
            };
        }
        let path = self.path.join(".");
        if merge {
            put(root, &path, &join_vals(&[&at(root, &path), value]))
        } else {
            put(root, &path, value)
        }
    }
}

/// Merge bindings in branch order so each rule retains its first reaching trace.
pub(super) fn join_bindings<'a, K: 'a + Clone + Eq + std::hash::Hash>(
    branches: impl IntoIterator<Item = impl IntoIterator<Item = (&'a K, &'a Val)>>,
) -> IndexMap<K, Val> {
    let mut env: IndexMap<K, Val> = IndexMap::new();
    for branch in branches {
        for (key, value) in branch {
            if let Some(current) = env.get_mut(key) {
                if !same(current, value) {
                    *current = join_vals(&[current, value]);
                }
            } else {
                env.insert(key.clone(), value.clone());
            }
        }
    }
    env
}

fn same(a: &Val, b: &Val) -> bool {
    Rc::ptr_eq(&a.taint, &b.taint) && Rc::ptr_eq(&a.fields, &b.fields)
}

/// Deepest property path kept apart.
const MAX_PATH: usize = 4;

pub fn clean() -> Val {
    Val::default()
}

pub fn val(taint: Taint) -> Val {
    Val {
        taint,
        fields: Rc::default(),
    }
}

/// Everything a value may hold: the object and all of its properties.
pub fn whole(v: &Val) -> Taint {
    if v.fields.is_empty() {
        v.taint.clone()
    } else {
        union(std::iter::once(&v.taint).chain(v.fields.values()))
    }
}

/// Own taint of a path: its written entry, else the nearest written prefix, else the object's taint.
fn own(v: &Val, path: &str) -> Taint {
    let mut p = path;
    loop {
        if let Some(t) = v.fields.get(p) {
            return t.clone();
        }
        match p.rfind('.') {
            None => return v.taint.clone(),
            Some(dot) => p = &p[..dot],
        }
    }
}

/// The value of the property at path.
pub fn at(v: &Val, path: &str) -> Val {
    let prefix = format!("{path}.");
    let fields: IndexMap<String, Taint> = v
        .fields
        .iter()
        .filter_map(|(k, t)| {
            k.strip_prefix(&prefix)
                .map(|rest| (rest.to_string(), t.clone()))
        })
        .collect();
    Val {
        taint: own(v, path),
        fields: Rc::new(fields),
    }
}

fn capped(path: &str) -> String {
    let parts: Vec<&str> = path.split('.').collect();
    if parts.len() > MAX_PATH {
        parts[..MAX_PATH].join(".")
    } else {
        path.to_string()
    }
}

/// v with the property at path replaced by w.
pub fn put(v: &Val, path: &str, w: &Val) -> Val {
    let key = capped(path);
    let prefix = format!("{key}.");
    let mut fields: IndexMap<String, Taint> = IndexMap::new();
    for (k, t) in v.fields.iter() {
        if *k != key && !k.starts_with(&prefix) {
            fields.insert(k.clone(), t.clone());
        }
    }
    fields.insert(key.clone(), w.taint.clone());
    for (k, t) in w.fields.iter() {
        let full = format!("{prefix}{k}");
        let sub = capped(&full);
        let next = if sub == full {
            t.clone()
        } else {
            union(fields.get(&sub).into_iter().chain(std::iter::once(t)))
        };
        fields.insert(sub, next);
    }
    Val {
        taint: v.taint.clone(),
        fields: Rc::new(fields),
    }
}

/// A value that may be any of vs: each path is tainted when it is in any of them.
pub fn join_vals(vs: &[&Val]) -> Val {
    match vs.len() {
        0 => return clean(),
        1 => return vs[0].clone(),
        _ => {}
    }
    if vs[1..].iter().all(|v| same(vs[0], v)) {
        return vs[0].clone();
    }
    let mut keys: Vec<&String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for v in vs {
        for k in v.fields.keys() {
            if seen.insert(k) {
                keys.push(k);
            }
        }
    }
    let mut fields: IndexMap<String, Taint> = IndexMap::new();
    for k in keys {
        let owns: Vec<Taint> = vs.iter().map(|v| own(v, k)).collect();
        fields.insert(k.clone(), union(owns.iter()));
    }
    Val {
        taint: union(vs.iter().map(|v| &v.taint)),
        fields: Rc::new(fields),
    }
}

/// join_vals over optional values (undefined ones are skipped).
pub fn join_opt(vs: &[Option<&Val>]) -> Val {
    let live: Vec<&Val> = vs.iter().flatten().copied().collect();
    join_vals(&live)
}

/// f applied to the object's taint and to each property's.
pub fn map_val(v: &Val, f: impl Fn(&Taint) -> Taint) -> Val {
    Val {
        taint: f(&v.taint),
        fields: Rc::new(v.fields.iter().map(|(k, t)| (k.clone(), f(t))).collect()),
    }
}

/// Everything a value says: val_key plus each trace's text and steps. Two runs of a function with equal identities
/// walk the same code on the same inputs and give the same results.
pub fn val_ident(v: Option<&Val>) -> String {
    let Some(v) = v else { return "-".into() };
    let one = |t: &Taint| {
        let mut parts: Vec<String> = t
            .iter()
            .map(|(r, tr)| format!("{r}@{}#{}#{}", tr.at, tr.text, tr.steps.join("\u{1}")))
            .collect();
        js::sort_strings(&mut parts);
        parts.join("\u{2}")
    };
    let mut fields: Vec<String> = v
        .fields
        .iter()
        .map(|(k, t)| format!("{k}={}", one(t)))
        .collect();
    js::sort_strings(&mut fields);
    format!("{}{{{}}}", one(&v.taint), fields.join("\u{3}"))
}

pub fn val_key(v: Option<&Val>) -> String {
    let Some(v) = v else { return "-".into() };
    if v.fields.is_empty() {
        return taint_key(&v.taint);
    }
    let mut parts: Vec<String> = v
        .fields
        .iter()
        .map(|(k, t)| format!("{k}={}", taint_key(t)))
        .collect();
    js::sort_strings(&mut parts);
    format!("{}{{{}}}", taint_key(&v.taint), parts.join(";"))
}

/// A URL or path argument whose text fixes the origin: "https://host/...", or a local "/path" (not "//host").
pub fn fixed_origin() -> &'static JsRegex {
    re!(r#"^(https?:\/\/[^/\s"'`$]+\/|\/[^/\\])"#)
}

pub fn flat(text: &str) -> String {
    super::stmt::flat(text, 120)
}
