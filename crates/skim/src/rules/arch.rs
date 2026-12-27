//! Architecture rules over the import graph (src/rules/arch.ts): forbidden, allowed, reachable, layers and import
//! cycles, with dependency-cruiser's conditions (pathNot, dependencyTypes, via, back-references).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use super::imports::{ImportEdge, import_edges};
use super::packages::import_evidence;
use crate::config::RulesConfig;
use crate::store::Store;
use skim_core::js::{self, Value};
use skim_core::jsre::JsRegex;
use skim_core::merkle::strongly_connected_components;
use skim_core::model::{FindingFact, Location, MODULE_NAME, finding_id};

/// The package.json dependency fields, for moreThanOneDependencyType (npm-bundled always comes with npm).
const DECLARING: &[&str] = &["npm", "npm-dev", "npm-optional", "npm-peer"];

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()
        .and_then(|o| o.get(key))
        .filter(|x| !matches!(x, Value::Null))
}

fn text(v: &Value, key: &str) -> Option<String> {
    field(v, key).and_then(Value::as_str).map(str::to_string)
}

fn regex_of(s: Option<String>) -> Option<JsRegex> {
    s.map(|s| JsRegex::new(&s, "").expect("validated regular expression"))
}

fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn strs<S: AsRef<str>>(v: &[S]) -> Value {
    Value::Array(v.iter().map(|x| Value::str(x.as_ref())).collect())
}

fn se(e: crate::store::StoreError) -> String {
    e.to_string()
}

struct FromMatcher {
    path: Option<JsRegex>,
    path_not: Option<JsRegex>,
}

impl FromMatcher {
    fn new(c: &Value) -> Self {
        FromMatcher {
            path: regex_of(text(c, "path")),
            path_not: regex_of(text(c, "pathNot")),
        }
    }

    /// Groups of from.path's match ([whole, $1, $2, ...]); None when the file does not satisfy the from condition.
    fn groups(&self, file: &str) -> Option<Vec<String>> {
        if self.path_not.as_ref().is_some_and(|r| r.test(file)) {
            return None;
        }
        let Some(path) = &self.path else {
            return Some(vec![file.to_string()]);
        };
        let m = path.exec(file)?;
        Some(
            (0..m.groups.len())
                .map(|i| m.get(i).unwrap_or_default())
                .collect(),
        )
    }
}

fn escape_regex(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if ".*+?^${}()|[]\\-".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A to.path or to.pathNot regex with $1..$9 replaced by from.path's groups, as literal text (dependency-cruiser's
/// back-references); after a backslash the dollar is itself. A group that is empty or took no part is the empty text,
/// which a quantifier may follow.
enum BackRef {
    Fixed(Rc<JsRegex>),
    Template(String, RefCell<HashMap<String, Rc<JsRegex>>>),
}

impl BackRef {
    fn new(source: String) -> Self {
        if !skim_core::re!(r"^(?:[^\\]|\\[\s\S])*?\$[1-9]").test(&source) {
            return BackRef::Fixed(Rc::new(
                JsRegex::new(&source, "").expect("validated regular expression"),
            ));
        }
        BackRef::Template(source, RefCell::default())
    }

    /// Err when a group's text makes the expression invalid, such as [$1-9] with a group that ends in x.
    fn get(&self, groups: &[String]) -> Result<Rc<JsRegex>, String> {
        match self {
            BackRef::Fixed(re) => Ok(re.clone()),
            BackRef::Template(source, cache) => {
                let key = groups.join("\0");
                if let Some(re) = cache.borrow().get(&key) {
                    return Ok(re.clone());
                }
                let mut in_class = false;
                let text =
                    skim_core::re!(r"\\[\s\S]|[[\]]|\$([1-9])", "g").replace_with(source, |m| {
                        let whole = m.get(0).unwrap_or_default();
                        let Some(n) = m.get(1).and_then(|n| n.parse::<usize>().ok()) else {
                            in_class = match whole.as_str() {
                                "[" => true,
                                "]" => false,
                                _ => in_class,
                            };
                            return whole;
                        };
                        match groups.get(n).map_or("", String::as_str) {
                            "" if !in_class => "(?:)".into(),
                            group => escape_regex(group),
                        }
                    });
                let re = Rc::new(JsRegex::new(&text, "").map_err(|e| {
                    format!("{source} becomes the invalid regular expression {text} for the groups of from.path: {e}")
                })?);
                cache.borrow_mut().insert(key, re.clone());
                Ok(re)
            }
        }
    }
}

/// A file condition (path must match, pathNot must not), with back-references; an external target passes pathNot and fails path.
struct PathMatcher {
    path: Option<BackRef>,
    path_not: Option<BackRef>,
}

impl PathMatcher {
    fn new(c: &Value) -> Self {
        PathMatcher {
            path: text(c, "path").map(BackRef::new),
            path_not: text(c, "pathNot").map(BackRef::new),
        }
    }

    /// The condition with from.path's groups filled in.
    fn with(&self, groups: &[String]) -> Result<Paths, String> {
        let fill = |r: &Option<BackRef>| r.as_ref().map(|r| r.get(groups)).transpose();
        Ok(Paths {
            path: fill(&self.path)?,
            path_not: fill(&self.path_not)?,
        })
    }
}

struct Paths {
    path: Option<Rc<JsRegex>>,
    path_not: Option<Rc<JsRegex>>,
}

impl Paths {
    fn test(&self, file: Option<&str>) -> bool {
        self.path
            .as_ref()
            .is_none_or(|p| file.is_some_and(|f| p.test(f)))
            && !self
                .path_not
                .as_ref()
                .is_some_and(|n| file.is_some_and(|f| n.test(f)))
    }
}

/// Matcher of an import target: every condition set must hold.
struct TargetMatcher {
    path: PathMatcher,
    package: Option<JsRegex>,
    dependency_types: Option<Vec<String>>,
    dependency_types_not: Option<Vec<String>>,
    could_not_resolve: Option<bool>,
    more_than_one: Option<bool>,
}

fn strings(v: &Value, key: &str) -> Option<Vec<String>> {
    field(v, key).and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    })
}

fn flag(v: &Value, key: &str) -> Option<bool> {
    match field(v, key) {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

impl TargetMatcher {
    fn new(c: &Value) -> Self {
        TargetMatcher {
            path: PathMatcher::new(c),
            package: text(c, "package").map(|p| {
                JsRegex::new(&format!("^(?:{p})$"), "").expect("validated regular expression")
            }),
            dependency_types: strings(c, "dependencyTypes"),
            dependency_types_not: strings(c, "dependencyTypesNot"),
            could_not_resolve: flag(c, "couldNotResolve"),
            more_than_one: flag(c, "moreThanOneDependencyType"),
        }
    }

    fn test(&self, e: &ImportEdge, groups: &[String]) -> Result<bool, String> {
        if !self.path.with(groups)?.test(e.to_file.as_deref()) {
            return Ok(false);
        }
        if let Some(pkg) = &self.package
            && !e.to_package.as_deref().is_some_and(|p| pkg.test(p))
        {
            return Ok(false);
        }
        let types = e.dependency_types();
        let has = |t: &String| types.contains(t);
        if self
            .dependency_types
            .as_ref()
            .is_some_and(|ts| !ts.iter().any(has))
            || self
                .dependency_types_not
                .as_ref()
                .is_some_and(|ts| ts.iter().any(has))
        {
            return Ok(false);
        }
        if self
            .could_not_resolve
            .is_some_and(|c| c != e.to_unresolved.is_some())
        {
            return Ok(false);
        }
        Ok(self.more_than_one.is_none_or(|m| {
            m == (types
                .iter()
                .filter(|t| DECLARING.contains(&t.as_str()))
                .count()
                > 1)
        }))
    }
}

fn types_note(e: &ImportEdge) -> String {
    let types = e.dependency_types();
    if types.is_empty() {
        String::new()
    } else {
        format!(" ({})", types.join(", "))
    }
}

type FileGraph<'e> = HashMap<String, Vec<&'e ImportEdge>>;

/// Project import graph: outgoing edges per file, sorted by target then line.
fn file_graph(edges: &[ImportEdge]) -> FileGraph<'_> {
    let mut next: FileGraph = HashMap::new();
    for e in edges {
        match &e.to_file {
            Some(to) if *to != e.from => next.entry(e.from.clone()).or_default().push(e),
            _ => {}
        }
    }
    for list in next.values_mut() {
        list.sort_by(|a, b| {
            js::cmp_utf16(a.to_file.as_deref().unwrap(), b.to_file.as_deref().unwrap()).then(
                a.edge
                    .provenance
                    .start_line
                    .cmp(&b.edge.provenance.start_line),
            )
        });
    }
    next
}

struct ViaCondition {
    via: Option<JsRegex>,
    via_not: Option<JsRegex>,
}

/// Shortest import chain (breadth-first over sorted neighbors) from start to each file is_target accepts. Modules strictly
/// between start and the target count for via and viaNot: with via the chain must pass through a matching module,
/// with viaNot none may lie on it.
fn chains<'e>(
    next: &FileGraph<'e>,
    start: &str,
    is_target: &dyn Fn(&str) -> bool,
    cond: &ViaCondition,
) -> HashMap<String, Vec<&'e ImportEdge>> {
    let mut out: HashMap<String, Vec<&ImportEdge>> = HashMap::new();
    // a state is a file plus whether the chain to it passed a via module (always true without via)
    let key = |file: &str, passed: bool| format!("{}{file}", u8::from(passed));
    let start_passed = cond.via.is_none();
    let mut back: HashMap<String, Option<(&ImportEdge, String)>> =
        HashMap::from([(key(start, start_passed), None)]);
    let mut queue: VecDeque<(String, bool)> = VecDeque::from([(start.to_string(), start_passed)]);
    while let Some((cur, passed)) = queue.pop_front() {
        for e in next.get(&cur).map_or(&[][..], Vec::as_slice) {
            let to = e.to_file.as_deref().unwrap();
            if passed && to != start && is_target(to) && !out.contains_key(to) {
                let mut chain = vec![*e];
                let mut k = key(&cur, passed);
                while let Some(Some((edge, prev))) = back.get(&k) {
                    chain.insert(0, edge);
                    k = prev.clone();
                }
                out.insert(to.to_string(), chain);
            }
            if to == start || cond.via_not.as_ref().is_some_and(|r| r.test(to)) {
                continue;
            }
            let next_passed = passed || cond.via.as_ref().is_some_and(|r| r.test(to));
            let k = key(to, next_passed);
            if back.contains_key(&k) {
                continue;
            }
            back.insert(k, Some((e, key(&cur, passed))));
            queue.push_back((to.to_string(), next_passed));
        }
    }
    out
}

/// The modules of a chain in order, from its first importer to its last target.
fn path_of(chain: &[&ImportEdge]) -> Vec<String> {
    std::iter::once(chain[0].from.clone())
        .chain(chain.iter().map(|e| e.to_file.clone().unwrap()))
        .collect()
}

fn comment_of(rule: &Value) -> String {
    text(rule, "comment")
        .filter(|c| !c.is_empty())
        .map_or(String::new(), |c| format!(": {c}"))
}

fn imports_of(store: &Store) -> Result<Vec<ImportEdge>, String> {
    Ok(import_edges(&store.import_facts().map_err(se)?))
}

/// A rule of the config whose back-reference gives no valid expression.
fn in_rule(rule: &str) -> impl Fn(String) -> String + '_ {
    move |e| format!("invalid .skim-rules.yaml: {rule}: to: {e}")
}

fn severity_of(v: &Value, key: &str) -> String {
    text(v, key).unwrap_or_else(|| "error".into())
}

pub fn allowed_findings(store: &Store, config: &RulesConfig) -> Result<Vec<FindingFact>, String> {
    let rules = config.get("allowed").as_array().unwrap_or_default();
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let rules: Vec<(FromMatcher, TargetMatcher)> = rules
        .iter()
        .map(|r| {
            (
                FromMatcher::new(field(r, "from").unwrap_or(&Value::Null)),
                TargetMatcher::new(field(r, "to").unwrap_or(&Value::Null)),
            )
        })
        .collect();
    let severity = config.rules().allowed_severity.as_str().to_owned();
    let permitted = |e: &ImportEdge| -> Result<bool, String> {
        for (i, (from, to)) in rules.iter().enumerate() {
            if let Some(g) = from.groups(&e.from)
                && to.test(e, &g).map_err(in_rule(&format!("allowed.{i}")))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let mut refused = Vec::new();
    for e in imports_of(store)? {
        if !permitted(&e)? {
            refused.push(e);
        }
    }
    Ok(refused
        .into_iter()
        .map(|e| {
            let loc = e.location();
            FindingFact {
                id: finding_id(
                    "allowed",
                    &loc,
                    &[e.edge.from_id.clone(), e.edge.to_id.clone()],
                ),
                rule_id: "allowed".into(),
                severity: severity.clone(),
                message: format!(
                    "{} imports {}{}, which no allowed rule permits",
                    e.from,
                    e.target(),
                    types_note(&e)
                ),
                location: loc,
                evidence: obj(vec![("import", import_evidence(&e))]),
            }
        })
        .collect())
}

/// Shortest import chain from each source to each target a reachable rule forbids (a direct import counts).
pub fn reachable_findings(store: &Store, config: &RulesConfig) -> Result<Vec<FindingFact>, String> {
    let rules = config.get("reachable").as_array().unwrap_or_default();
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let edges = imports_of(store)?;
    let next = file_graph(&edges);
    let files: Vec<String> = store
        .files()
        .map_err(se)?
        .iter()
        .map(|f| f.path.clone())
        .collect();
    let mut out = Vec::new();
    for rule in rules {
        let name = text(rule, "name").unwrap_or_default();
        let to_cond = field(rule, "to").unwrap_or(&Value::Null);
        let from = FromMatcher::new(field(rule, "from").unwrap_or(&Value::Null));
        let to = PathMatcher::new(to_cond);
        let cond = ViaCondition {
            via: regex_of(text(to_cond, "via")),
            via_not: regex_of(text(to_cond, "viaNot")),
        };
        for start in &files {
            let Some(groups) = from.groups(start) else {
                continue;
            };
            let to = to
                .with(&groups)
                .map_err(in_rule(&format!("reachable rule \"{name}\"")))?;
            let found = chains(
                &next,
                start,
                &|f| to.test(Some(f)) && from.groups(f).is_none(),
                &cond,
            );
            let mut targets: Vec<&String> = found.keys().collect();
            targets.sort_by(|a, b| js::cmp_utf16(a, b));
            for target in targets {
                let chain = &found[target];
                let loc = chain[0].location();
                let rule_id = format!("reachable:{name}");
                let path = path_of(chain);
                let chain_json: Vec<Value> = chain
                    .iter()
                    .map(|e| {
                        obj(vec![
                            ("from", Value::str(e.from.clone())),
                            ("to", Value::str(e.to_file.clone().unwrap())),
                            ("line", Value::Number(e.edge.provenance.start_line as f64)),
                            ("dependencyTypes", strs(e.dependency_types())),
                        ])
                    })
                    .collect();
                out.push(FindingFact {
                    id: finding_id(&rule_id, &loc, &[format!("{start}#{MODULE_NAME}"), format!("{target}#{MODULE_NAME}")]),
                    message: format!("{start} reaches {target} through {} imports ({}), which rule \"{name}\" forbids{}", chain.len(), path.join(" -> "), comment_of(rule)),
                    rule_id,
                    severity: severity_of(rule, "severity"),
                    location: loc,
                    evidence: obj(vec![("rule", Value::str(name.clone())), ("path", strs(&path)), ("chain", Value::Array(chain_json))]),
                });
            }
        }
    }
    Ok(out)
}

/// TS/JS and Python files (the languages whose files form an import graph) that import nothing and nothing imports.
fn orphans(store: &Store, edges: &[ImportEdge]) -> Result<Vec<String>, String> {
    let mut linked: HashSet<&str> = HashSet::new();
    for e in edges {
        linked.insert(&e.from);
        if let Some(t) = &e.to_file {
            linked.insert(t);
        }
    }
    let mut out: Vec<String> = store
        .files()
        .map_err(se)?
        .iter()
        .filter(|f| {
            matches!(f.language.as_str(), "typescript" | "javascript" | "python")
                && !linked.contains(f.path.as_str())
        })
        .map(|f| f.path.clone())
        .collect();
    js::sort_strings(&mut out);
    Ok(out)
}

/// Imports a forbidden rule matches; with to.circular only those that close an import cycle (honoring via and viaNot).
/// A rule with from.orphan matches files instead: orphans satisfying from.path and from.pathNot.
pub fn forbidden_findings(store: &Store, config: &RulesConfig) -> Result<Vec<FindingFact>, String> {
    let rules = config.get("forbidden").as_array().unwrap_or_default();
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let edges = imports_of(store)?;
    let next = file_graph(&edges);
    let mut out = Vec::new();
    let mut orphan_files: Option<Vec<String>> = None;
    for rule in rules {
        let name = text(rule, "name").unwrap_or_default();
        let severity = severity_of(rule, "severity");
        let from = FromMatcher::new(field(rule, "from").unwrap_or(&Value::Null));
        let rule_id = format!("forbidden:{name}");
        let Some(to_cond) = field(rule, "to") else {
            if orphan_files.is_none() {
                orphan_files = Some(orphans(store, &edges)?);
            }
            for file in orphan_files
                .as_ref()
                .unwrap()
                .iter()
                .filter(|f| from.groups(f).is_some())
            {
                let loc = Location {
                    file: file.clone(),
                    start_line: 1,
                    end_line: 1,
                };
                out.push(FindingFact {
                    id: finding_id(&rule_id, &loc, &[format!("{file}#{MODULE_NAME}")]),
                    rule_id: rule_id.clone(),
                    severity: severity.clone(),
                    message: format!("{file} is an orphan (no imports and no importers), which rule \"{name}\" forbids{}", comment_of(rule)),
                    location: loc,
                    evidence: obj(vec![("rule", Value::str(name.clone())), ("orphan", Value::str(file.clone()))]),
                });
            }
            continue;
        };
        let to = TargetMatcher::new(to_cond);
        let cond = ViaCondition {
            via: regex_of(text(to_cond, "via")),
            via_not: regex_of(text(to_cond, "viaNot")),
        };
        let circular = matches!(field(to_cond, "circular"), Some(Value::Bool(true)));
        let why = format!("rule \"{name}\" forbids{}", comment_of(rule));
        for e in &edges {
            let Some(groups) = from.groups(&e.from) else {
                continue;
            };
            if !to
                .test(e, &groups)
                .map_err(in_rule(&format!("forbidden rule \"{name}\"")))?
            {
                continue;
            }
            let loc = e.location();
            let id = finding_id(
                &rule_id,
                &loc,
                &[e.edge.from_id.clone(), e.edge.to_id.clone()],
            );
            if !circular {
                out.push(FindingFact {
                    id,
                    rule_id: rule_id.clone(),
                    severity: severity.clone(),
                    message: format!(
                        "{} imports {}{}, which {why}",
                        e.from,
                        e.target(),
                        types_note(e)
                    ),
                    location: loc,
                    evidence: obj(vec![
                        ("rule", Value::str(name.clone())),
                        ("import", import_evidence(e)),
                    ]),
                });
                continue;
            }
            let Some(to_file) = e.to_file.as_deref().filter(|t| *t != e.from) else {
                continue;
            };
            // the cycle: this import, then the shortest chain from its target back to the importer; the target counts for via
            if cond.via_not.as_ref().is_some_and(|r| r.test(to_file)) {
                continue;
            }
            let start_via = cond.via.as_ref().is_some_and(|r| r.test(to_file));
            let back_cond = ViaCondition {
                via: if start_via { None } else { cond.via.clone() },
                via_not: cond.via_not.clone(),
            };
            let found = chains(&next, to_file, &|f| f == e.from, &back_cond);
            let Some(rest) = found.get(&e.from) else {
                continue;
            };
            let cycle: Vec<String> = std::iter::once(e.from.clone())
                .chain(path_of(rest))
                .collect();
            out.push(FindingFact {
                id,
                rule_id: rule_id.clone(),
                severity: severity.clone(),
                message: format!(
                    "{} imports {to_file}{} in the cycle {}, which {why}",
                    e.from,
                    types_note(e),
                    cycle.join(" -> ")
                ),
                location: loc,
                evidence: obj(vec![
                    ("rule", Value::str(name.clone())),
                    ("import", import_evidence(e)),
                    ("cycle", strs(&cycle)),
                ]),
            });
        }
    }
    Ok(out)
}

pub fn layer_findings(store: &Store, config: &RulesConfig) -> Result<Vec<FindingFact>, String> {
    let layers = config.get("layers").as_array().unwrap_or_default();
    if layers.is_empty() {
        return Ok(Vec::new());
    }
    let patterns: Vec<(String, JsRegex)> = layers
        .iter()
        .map(|l| {
            (
                text(l, "name").unwrap_or_default(),
                regex_of(text(l, "path")).expect("layer path"),
            )
        })
        .collect();
    let layer_of = |file: &str| patterns.iter().position(|(_, re)| re.test(file));
    let severity = config.rules().layer_severity.as_str().to_owned();
    let mut out = Vec::new();
    for e in imports_of(store)? {
        let Some(to_file) = e.to_file.as_deref() else {
            continue;
        };
        let (Some(from), Some(to)) = (layer_of(&e.from), layer_of(to_file)) else {
            continue;
        };
        if from <= to {
            continue;
        }
        let loc = e.location();
        let (from_layer, to_layer) = (&patterns[from].0, &patterns[to].0);
        let order: Vec<&str> = patterns.iter().map(|(n, _)| n.as_str()).collect();
        out.push(FindingFact {
            id: finding_id(
                "layers",
                &loc,
                &[e.edge.from_id.clone(), e.edge.to_id.clone()],
            ),
            rule_id: "layers".into(),
            severity: severity.clone(),
            message: format!(
                "{} (layer {from_layer}) imports {to_file} from the higher layer {to_layer}",
                e.from
            ),
            location: loc,
            evidence: obj(vec![
                ("fromLayer", Value::str(from_layer.clone())),
                ("toLayer", Value::str(to_layer.clone())),
                ("order", strs(&order)),
                ("import", import_evidence(&e)),
            ]),
        });
    }
    Ok(out)
}

/// Shortest import cycle from start back to it inside one component (breadth-first over sorted neighbors).
fn shortest_cycle(next: &HashMap<String, Vec<String>>, start: &str) -> Vec<String> {
    let mut back: HashMap<String, String> = HashMap::new();
    let mut queue = VecDeque::from([start.to_string()]);
    while let Some(cur) = queue.pop_front() {
        for to in next.get(&cur).map_or(&[][..], Vec::as_slice) {
            if to == start {
                let mut path = vec![cur.clone()];
                let mut at = cur.clone();
                while at != start {
                    at = back[&at].clone();
                    path.insert(0, at.clone());
                }
                path.push(start.to_string());
                return path;
            }
            if back.contains_key(to) {
                continue;
            }
            back.insert(to.clone(), cur.clone());
            queue.push_back(to.clone());
        }
    }
    Vec::new()
}

/// How many suggested edges a cycle finding names.
const SUGGESTED_EDGES: usize = 3;

/// Import cycles: each strongly connected component of two or more files. Evidence names the shortest cycle through
/// every member and, as advice, the imports most of those cycles share: cutting one breaks the most of them.
pub fn cycle_findings(store: &Store, config: &RulesConfig) -> Result<Vec<FindingFact>, String> {
    let Some(no_circular) = config.rules().no_circular else {
        return Ok(Vec::new());
    };
    let severity = no_circular.severity.as_str().to_owned();
    let edges: Vec<ImportEdge> = imports_of(store)?
        .into_iter()
        .filter(|e| e.to_file.is_some())
        .collect();
    let files: Vec<String> = store
        .files()
        .map_err(se)?
        .iter()
        .map(|f| f.path.clone())
        .collect();
    let mut graph: HashMap<String, Vec<String>> =
        files.iter().map(|f| (f.clone(), Vec::new())).collect();
    for e in &edges {
        let to = e.to_file.clone().unwrap();
        if graph.contains_key(&to)
            && let Some(list) = graph.get_mut(&e.from)
        {
            list.push(to);
        }
    }
    let mut out = Vec::new();
    for scc in strongly_connected_components(&files, &graph) {
        if scc.len() < 2 {
            continue;
        }
        let members: HashSet<&String> = scc.iter().collect();
        let inner_edges: Vec<&ImportEdge> = edges
            .iter()
            .filter(|e| members.contains(&e.from) && members.contains(e.to_file.as_ref().unwrap()))
            .collect();
        let inner: Vec<(String, String, i64)> = inner_edges
            .iter()
            .map(|e| {
                (
                    e.from.clone(),
                    e.to_file.clone().unwrap(),
                    e.edge.provenance.start_line,
                )
            })
            .collect();
        let mut next: HashMap<String, Vec<String>> = HashMap::new();
        for (from, to, _) in &inner {
            let list = next.entry(from.clone()).or_default();
            if !list.contains(to) {
                list.push(to.clone());
            }
            js::sort_strings(list);
        }
        let mut cycles: Vec<(String, Vec<String>)> = Vec::new();
        let mut sorted_members = scc.clone();
        js::sort_strings(&mut sorted_members);
        for m in &sorted_members {
            let c = shortest_cycle(&next, m);
            if c.is_empty() {
                continue;
            }
            // one cycle reached from each of its members: keep it once, keyed by its rotation starting at the least file
            let ring = &c[..c.len() - 1];
            let mut sorted_ring = ring.to_vec();
            js::sort_strings(&mut sorted_ring);
            let least = ring.iter().position(|x| *x == sorted_ring[0]).unwrap_or(0);
            let rotated: Vec<String> = ring[least..]
                .iter()
                .chain(&ring[..least])
                .cloned()
                .collect();
            let key = rotated.join("\0");
            if !cycles.iter().any(|(k, _)| *k == key) {
                let mut full = rotated.clone();
                full.push(rotated[0].clone());
                cycles.push((key, full));
            }
        }
        let mut uses: Vec<(String, usize)> = Vec::new();
        for (_, c) in &cycles {
            for w in c.windows(2) {
                let k = format!("{}\0{}", w[0], w[1]);
                match uses.iter_mut().find(|(x, _)| *x == k) {
                    Some(u) => u.1 += 1,
                    None => uses.push((k, 1)),
                }
            }
        }
        uses.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| js::cmp_utf16(&a.0, &b.0)));
        let suggested: Vec<Value> = uses
            .iter()
            .take(SUGGESTED_EDGES)
            .map(|(k, n)| {
                let (from, to) = k.split_once('\0').unwrap();
                let e = inner_edges
                    .iter()
                    .find(|x| x.from == from && x.to_file.as_deref() == Some(to))
                    .expect("suggested edge exists");
                obj(vec![
                    ("from", Value::str(from)),
                    ("to", Value::str(to)),
                    ("line", Value::Number(e.edge.provenance.start_line as f64)),
                    ("cycles", Value::Number(*n as f64)),
                    (
                        "typeOnly",
                        Value::Bool(e.dependency_types().iter().any(|t| t == "type-only")),
                    ),
                ])
            })
            .collect();
        // the imports a type-only edge erases do not exist at run time: the cycle is a runtime one only when the
        // value imports alone still close a ring
        let is_type_only = |e: &ImportEdge| e.dependency_types().iter().any(|t| t == "type-only");
        let type_only_edges = inner_edges.iter().filter(|e| is_type_only(e)).count();
        let mut value_graph: HashMap<String, Vec<String>> =
            scc.iter().map(|f| (f.clone(), Vec::new())).collect();
        for e in inner_edges.iter().filter(|e| !is_type_only(e)) {
            if let Some(list) = value_graph.get_mut(&e.from) {
                list.push(e.to_file.clone().unwrap());
            }
        }
        let runtime_cycle = strongly_connected_components(&scc, &value_graph)
            .iter()
            .any(|c| c.len() >= 2);
        let first = &inner[0];
        let loc = Location {
            file: first.0.clone(),
            start_line: first.2,
            end_line: first.2,
        };
        let imports: Vec<Value> = inner
            .iter()
            .map(|(f, t, l)| {
                obj(vec![
                    ("from", Value::str(f.clone())),
                    ("to", Value::str(t.clone())),
                    ("line", Value::Number(*l as f64)),
                ])
            })
            .collect();
        out.push(FindingFact {
            id: finding_id(
                "no-circular",
                &loc,
                &scc.iter()
                    .map(|f| format!("{f}#{MODULE_NAME}"))
                    .collect::<Vec<_>>(),
            ),
            rule_id: "no-circular".into(),
            severity: severity.clone(),
            message: format!("import cycle between {}", scc.join(", ")),
            location: loc,
            evidence: obj(vec![
                ("members", strs(&scc)),
                ("imports", Value::Array(imports)),
                (
                    "cycles",
                    Value::Array(cycles.iter().map(|(_, c)| strs(c)).collect()),
                ),
                ("suggested", Value::Array(suggested)),
                (
                    "runtimeImports",
                    Value::Number((inner_edges.len() - type_only_edges) as f64),
                ),
                ("typeOnlyImports", Value::Number(type_only_edges as f64)),
                ("runtimeCycle", Value::Bool(runtime_cycle)),
            ]),
        });
    }
    Ok(out)
}
