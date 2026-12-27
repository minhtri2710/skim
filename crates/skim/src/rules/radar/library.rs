//! Peer groups of libraries and command-line tools from structure alone. A package's exports: the functions its entry
//! modules (package.json main, module, exports, browser) export, by declaration, by a named re-export or by export *,
//! grouped by contract (the parameter and result types without parameter names); Go and Python packages likewise
//! (api). A bin's commands: the project functions a switch of a package bin dispatches to, one string case to one
//! function no other case calls. A file's commands (cli): the project functions Commander or yargs registrations bind
//! as handlers, or a const object map the file indexes by its command-line input and calls. Nothing else is grouped: an
//! export from another package, a contract no other export shares, a case that calls more than one project function
//! or none, a handler that is not one project function of the same package make no group and are counted as
//! omissions.

mod api;
mod cli;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use tsrs_ast::{Kind, Node, SourceFile, SourceFileParseOptions};
use tsrs_core::{P, tspath};

use super::{Inputs, file_of};
use crate::error::Result;
use crate::extract::util::{children, end, expression, line_of, start};
use crate::rules::metrics::FUNCTION_KINDS;
use crate::store::Store;
use skim_core::js::{self, Object, Value};

const ENTRY_FIELDS: &[&str] = &["main", "module", "exports", "browser"];

struct Package {
    dir: String,
    name: String,
    json: Object,
}

/// Strings of a manifest field, keyed by the name a bin gets (the package's for a single bin path).
fn named_strings(name: &str, v: Option<&Value>, out: &mut Vec<(String, String)>) {
    match v {
        Some(Value::String(s)) => out.push((name.to_string(), s.clone())),
        Some(Value::Object(o)) => {
            for (k, x) in o.iter() {
                named_strings(&k, Some(x), out);
            }
        }
        Some(Value::Array(a)) => a.iter().for_each(|x| named_strings(name, Some(x), out)),
        _ => {}
    }
}

/// The parameter list without parameter names: (name: string, opts?: O) => R gives (string, ?O) => R; type parameters
/// and the result are kept. None for a function without parameters, which shares no contract worth a group, and for a
/// signature not read.
fn contract(signature: &str) -> Option<String> {
    let bytes = signature.as_bytes();
    let (mut depth, mut open, mut from) = (0i32, None, 0);
    let mut params: Vec<(usize, usize)> = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' if depth == 0 && open.is_none() => {
                open = Some(i);
                from = i + 1;
                depth += 1;
            }
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if i > 0 && bytes[i - 1] == b'=' => {}
            b')' | b']' | b'}' | b'>' => {
                depth -= 1;
                if depth == 0 && b == b')' && open.is_some() {
                    params.push((from, i));
                    let name = skim_core::re!(r"^\s*(\.\.\.)?[\w$]+(\?)?\s*:\s*");
                    let shown: Vec<String> = params
                        .iter()
                        .map(|&(a, b)| {
                            let p = &signature[a..b];
                            match name.exec(p) {
                                Some(m) => format!(
                                    "{}{}{}",
                                    m.get(1).unwrap_or_default(),
                                    m.get(2).unwrap_or_default(),
                                    p[m.get(0).unwrap_or_default().len()..].trim()
                                ),
                                None => p.trim().to_string(),
                            }
                        })
                        .filter(|p| !p.is_empty())
                        .collect();
                    return (!shown.is_empty()).then(|| {
                        format!(
                            "{}({}){}",
                            &signature[..open.unwrap_or(0)],
                            shown.join(", "),
                            &signature[i + 1..]
                        )
                    });
                }
            }
            b',' if depth == 1 && open.is_some() => {
                params.push((from, i));
                from = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// One parse of an indexed TypeScript or JavaScript text; nodes do not leave f.
fn parse<T>(path: &str, text: &str, f: impl FnOnce(P<SourceFile>) -> T) -> T {
    let region = tsrs_core::arena::Region::new_scratch(64 << 10);
    let _scratch = region.enter_scratch();
    let name = format!("/{path}");
    let opts = SourceFileParseOptions {
        file_name: name.clone(),
        path: tspath::Path::new(name.as_str()),
        ..Default::default()
    };
    let sf = tsrs_parser::parse_source_file(
        opts,
        text,
        tsrs_core::ensure_script_kind_from_file_name(&name),
    );
    f(sf)
}

/// Value re-exports of a module: (first line, last line, true for export *). A namespace export (export * as ns)
/// exports one object, not its functions, and a type-only one exports no function.
fn reexports(sf: P<SourceFile>) -> Vec<(i64, i64, bool)> {
    children(sf.as_node())
        .into_iter()
        .filter(|n| n.kind() == Kind::ExportDeclaration)
        .filter_map(|n| {
            let d = n.as_export_declaration();
            if d.is_type_only || d.module_specifier.is_none() {
                return None;
            }
            let star = match d.export_clause {
                None => true,
                Some(c) if c.kind() == Kind::NamedExports => false,
                Some(_) => return None,
            };
            Some((line_of(sf, start(n)), line_of(sf, end(n)), star))
        })
        .collect()
}

/// The string cases of each switch with at least two: (line of the switch, [(label, first line, last line)]).
fn string_switches(sf: P<SourceFile>) -> Vec<(i64, Vec<(String, i64, i64)>)> {
    fn walk(sf: P<SourceFile>, n: P<Node>, out: &mut Vec<(i64, Vec<(String, i64, i64)>)>) {
        if n.kind() == Kind::SwitchStatement {
            let clauses = n
                .as_switch_statement()
                .case_block
                .as_case_block()
                .clauses
                .nodes();
            let cases: Vec<(String, i64, i64)> = clauses
                .iter()
                .filter(|c| c.kind() == Kind::CaseClause)
                .filter_map(|c| {
                    let e = expression(*c)?;
                    matches!(
                        e.kind(),
                        Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral
                    )
                    .then(|| {
                        (
                            e.text().to_string(),
                            line_of(sf, start(*c)),
                            line_of(sf, end(*c)),
                        )
                    })
                })
                .collect();
            let all = clauses
                .iter()
                .filter(|c| c.kind() == Kind::CaseClause)
                .count();
            if cases.len() >= 2 && cases.len() == all {
                out.push((line_of(sf, start(n)), cases));
            }
        }
        for c in children(n) {
            walk(sf, c, out);
        }
    }
    let mut out = Vec::new();
    walk(sf, sf.as_node(), &mut out);
    out
}

/// What files in scope register, export or dispatch to although it is declared outside the scope: (language, PEERS entry).
pub(super) type Outside = BTreeSet<(String, &'static str)>;

struct Cx<'a, 'b, 'w> {
    store: &'a Store,
    inputs: &'a Inputs<'b, 'w>,
    /// Function symbols looked up so far: their signature, None for other ids.
    functions: HashMap<String, Option<String>>,
    known: HashSet<String>,
    packages: Vec<Package>,
    /// Functions assigned again after their declaration, outside test files: their name does not say what runs.
    reassigned: BTreeSet<String>,
    /// The module bindings each TS/JS file assigns again.
    assigned: HashMap<String, HashSet<String>>,
    omissions: Vec<String>,
    outside: Outside,
}

/// The functions one package exports, by id.
struct Exports {
    /// Declared in the package (Go: in its module).
    ids: BTreeSet<String>,
    /// Declared in another.
    foreign: Vec<String>,
    contract: fn(&str) -> Option<String>,
    /// Why a foreign one, and one without a contract, is not grouped.
    words: [&'static str; 2],
    /// The languages of the modules in scope that export them; none when only a module outside the scope does.
    languages: BTreeSet<String>,
}

impl Exports {
    /// Whether the package has something to say: an export of its own, or one declared outside the scope.
    fn any(&self, cx: &Cx) -> bool {
        !self.ids.is_empty()
            || self
                .foreign
                .iter()
                .any(|id| !(cx.inputs.scope)(file_of(id)))
    }
}

/// Groups the exports of a package by contract. The contracts are compared among all of them, and what is not grouped
/// is counted for those declared in scope; the others are counted when a module in scope exports them, as the package
/// then has exports that the report does not compare.
fn group(
    cx: &mut Cx,
    label: &str,
    exports: Exports,
    groups: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<()> {
    let scope = cx.inputs.scope;
    let within = |id: &String| scope(file_of(id));
    let outside: BTreeSet<&String> = exports
        .ids
        .iter()
        .chain(&exports.foreign)
        .filter(|id| !within(id))
        .collect();
    let outside = if exports.languages.is_empty() {
        0
    } else {
        outside.len()
    };
    let foreign = exports.foreign.iter().filter(|id| within(id)).count();
    let mut by_contract: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut bare = 0;
    for id in exports.ids {
        match cx.function(&id)?.and_then(exports.contract) {
            Some(shape) => {
                by_contract.entry(shape).or_default().insert(id);
            }
            None => bare += usize::from(within(&id)),
        }
    }
    let lone = by_contract
        .values()
        .filter(|ids| ids.len() < 2 && ids.iter().all(within))
        .count();
    for (n, why) in [
        (foreign, exports.words[0]),
        (bare, exports.words[1]),
        (
            lone,
            "share their contract with no other export: no peer group",
        ),
        (outside, "declared outside the scope: not compared"),
    ] {
        if n > 0 {
            cx.omissions
                .push(format!("exports of package {label}: {n} function(s) {why}"));
        }
    }
    if outside > 0 {
        let of = |l| (l, super::PACKAGE_EXPORTS);
        cx.outside.extend(exports.languages.into_iter().map(of));
    }
    for (shape, ids) in by_contract.into_iter().filter(|(_, ids)| ids.len() >= 2) {
        groups
            .entry(format!("exports of package {label}, contract {shape}"))
            .or_default()
            .extend(ids);
    }
    Ok(())
}

/// Adds a command group of a file in scope; the commands declared outside the scope are counted, not compared.
fn bind(
    cx: &mut Cx,
    label: String,
    language: &str,
    bound: BTreeSet<String>,
    groups: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let scope = cx.inputs.scope;
    let outside = bound.iter().filter(|id| !scope(file_of(id))).count();
    if outside > 0 {
        cx.omissions.push(super::not_compared(&label, outside));
        cx.outside
            .insert((language.to_string(), super::BIN_COMMANDS));
    }
    if !bound.is_empty() {
        groups.entry(label).or_default().extend(bound);
    }
}

/// The label of each package by its directory: its name, with the directory when another package has that name too. A
/// package is its directory; two of one name are never one group.
fn labels(packages: impl Iterator<Item = (String, String)>) -> HashMap<String, String> {
    let packages: Vec<(String, String)> = packages.collect();
    let mut named: HashMap<String, usize> = HashMap::new();
    for (_, name) in &packages {
        *named.entry(name.clone()).or_default() += 1;
    }
    packages
        .into_iter()
        .map(|(dir, name)| {
            let label = if named[&name] > 1 {
                let at = dir.trim_end_matches('/');
                format!("{name} ({})", if at.is_empty() { "." } else { at })
            } else {
                name
            };
            (dir, label)
        })
        .collect()
}

impl Cx<'_, '_, '_> {
    /// The package whose manifest is nearest above a file.
    fn owner(&self, file: &str) -> Option<usize> {
        self.packages
            .iter()
            .enumerate()
            .filter(|(_, p)| file.starts_with(&p.dir))
            .max_by_key(|(_, p)| p.dir.len())
            .map(|(i, _)| i)
    }

    /// The signature of a function symbol; None for any other id, and for a function assigned again.
    fn function(&mut self, id: &str) -> Result<Option<&str>> {
        if !self.functions.contains_key(id) {
            let s = self
                .store
                .get_symbol(id)?
                .filter(|s| FUNCTION_KINDS.contains(&s.kind.as_str()))
                .map(|s| s.signature);
            let again = s.is_some()
                && (self.assigned_at_home(id)?
                    || self.store.refs_to(id)?.iter().any(|r| {
                        r.kind == "write" && (self.inputs.is_test)(file_of(&r.from_id)).is_none()
                    }));
            let s = if again {
                if (self.inputs.scope)(file_of(id)) {
                    self.reassigned.insert(id.to_string());
                }
                None
            } else {
                s
            };
            self.functions.insert(id.to_string(), s);
        }
        Ok(self.functions[id].as_deref())
    }

    /// Whether a TS/JS module assigns its own function again; only the module itself can.
    fn assigned_at_home(&mut self, id: &str) -> Result<bool> {
        let Some((file, name)) = id.split_once('#') else {
            return Ok(false);
        };
        if !self.known.contains(file) || name.contains('.') {
            return Ok(false);
        }
        if !self.assigned.contains_key(file) {
            // a changed file is named where it is read
            let names = match self.inputs.source.indexed(file) {
                Ok(t) => parse(file, &t.text, |sf| {
                    crate::rules::config_ast::assigned_names(sf.as_node())
                }),
                Err(crate::error::Error::Stale(_)) => HashSet::new(),
                Err(e) => return Err(e),
            };
            self.assigned.insert(file.to_string(), names);
        }
        Ok(self.assigned[file].contains(name))
    }

    /// The indexed text of a file, or an omission when it changed since it was indexed.
    fn text(&mut self, file: &str, what: &str) -> Result<Option<String>> {
        match self.inputs.source.indexed(file) {
            Ok(t) => Ok(Some(t.text.clone())),
            Err(crate::error::Error::Stale(_)) => {
                self.omissions.push(format!(
                    "{file}: changed since it was indexed: its {what} not read"
                ));
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// The functions a module exports, its re-exports followed (each module once).
    fn exports(
        &mut self,
        file: &str,
        seen: &mut HashSet<String>,
        out: &mut BTreeSet<String>,
    ) -> Result<()> {
        if !seen.insert(file.to_string()) {
            return Ok(());
        }
        for s in self.store.list_symbols(Some(file))? {
            if s.exported
                && FUNCTION_KINDS.contains(&s.kind.as_str())
                && self.function(&s.id)?.is_some()
            {
                out.insert(s.id);
            }
        }
        let Some(text) = self.text(file, "re-exports are")? else {
            return Ok(());
        };
        let decls = parse(file, &text, reexports);
        if decls.is_empty() {
            return Ok(());
        }
        let module = format!("{file}#<module>");
        let edges = self.store.edges_from(&module, Some(&["imports"]))?;
        let refs = self.store.refs_from(&module)?;
        for (first, last, star) in decls {
            let within = |l: i64| (first..=last).contains(&l);
            if star {
                let targets: BTreeSet<String> = edges
                    .iter()
                    .filter(|e| within(e.provenance.start_line))
                    .filter_map(|e| e.to_id.strip_suffix("#<module>").map(str::to_string))
                    .collect();
                for t in targets {
                    self.exports(&t, seen, out)?;
                }
            } else {
                for r in refs
                    .iter()
                    .filter(|r| r.kind == "import" && within(r.range.start_line))
                {
                    if self.function(&r.to_id)?.is_some() {
                        out.insert(r.to_id.clone());
                    }
                }
            }
        }
        Ok(())
    }
}

fn source_of(cx: &Cx, dir: &str, path: &str) -> Option<String> {
    crate::rules::unused::source_of(dir, path, &cx.known)
}

/// The package-export and bin-command groups by label; what was seen but not grouped, and what is declared outside the scope.
pub(super) fn groups(
    store: &Store,
    languages: &HashMap<String, String>,
    inputs: &Inputs,
    groups: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<(Vec<String>, Outside)> {
    let script = |l: &str| l == "typescript" || l == "javascript";
    let known: HashSet<String> = languages
        .iter()
        .filter(|(_, l)| script(l))
        .map(|(f, _)| f.clone())
        .collect();
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for f in &known {
        let mut at = f.as_str();
        while let Some(i) = at.rfind('/') {
            at = &at[..i];
            dirs.insert(format!("{at}/"));
        }
    }
    if !known.is_empty() {
        dirs.insert(String::new());
    }
    let mut packages = Vec::new();
    for dir in dirs {
        let Some(text) = (inputs.read)(&format!("{dir}package.json")) else {
            continue;
        };
        if let Ok(Value::Object(json)) = js::parse_json(&text) {
            let name = json
                .get("name")
                .and_then(Value::as_str)
                .map_or_else(|| format!("{dir}package.json"), str::to_string);
            packages.push(Package { dir, name, json });
        }
    }
    let mut cx = Cx {
        store,
        inputs,
        functions: HashMap::new(),
        known,
        packages,
        reassigned: BTreeSet::new(),
        assigned: HashMap::new(),
        omissions: vec![],
        outside: Outside::new(),
    };
    let named = labels(cx.packages.iter().map(|p| (p.dir.clone(), p.name.clone())));
    for p in 0..cx.packages.len() {
        let (dir, name) = (cx.packages[p].dir.clone(), cx.packages[p].name.clone());
        let mut entries = Vec::new();
        for k in ENTRY_FIELDS {
            named_strings(&name, cx.packages[p].json.get(k), &mut entries);
        }
        let mut bins = Vec::new();
        named_strings(&name, cx.packages[p].json.get("bin"), &mut bins);
        let name = named[&dir].clone();
        let mut exported = BTreeSet::new();
        let mut seen = HashSet::new();
        let mut entry_files = BTreeSet::new();
        for (_, path) in &entries {
            if let Some(f) = source_of(&cx, &dir, path) {
                entry_files.insert(f);
            }
        }
        for f in &entry_files {
            cx.exports(f, &mut seen, &mut exported)?;
        }
        let (ids, foreign): (BTreeSet<String>, BTreeSet<String>) = exported
            .into_iter()
            .partition(|id| cx.owner(file_of(id)) == Some(p));
        let exports = Exports {
            ids,
            foreign: foreign.into_iter().collect(),
            contract,
            words: [
                "re-exported from another package: not grouped",
                "take no parameters or have no signature: no contract to share",
            ],
            languages: entry_files
                .iter()
                .filter(|f| (inputs.scope)(f))
                .map(|f| languages[f].clone())
                .collect(),
        };
        group(&mut cx, &name, exports, groups)?;
        for (bin, path) in &bins {
            let Some(file) = source_of(&cx, &dir, path) else {
                if (inputs.scope)(&dir) {
                    cx.omissions.push(format!(
                        "bin {bin} of package {name}: no indexed source for {path}: no command group"
                    ));
                }
                continue;
            };
            if !(inputs.scope)(&file) {
                continue;
            }
            let Some(text) = cx.text(&file, "commands are")? else {
                continue;
            };
            let switches = parse(&file, &text, string_switches);
            if switches.is_empty() {
                cx.omissions.push(format!(
                    "bin {bin} of package {name} ({file}): no switch over string cases: no command group"
                ));
                continue;
            }
            let mut calls: Vec<(i64, String)> = Vec::new();
            for s in store.list_symbols(Some(&file))? {
                for e in store.edges_from(&s.id, Some(&["calls", "instantiates"]))? {
                    if cx.owner(file_of(&e.to_id)) == Some(p) && cx.function(&e.to_id)?.is_some() {
                        calls.push((e.provenance.start_line, e.to_id));
                    }
                }
            }
            for (line, cases) in switches {
                let per: Vec<BTreeSet<&String>> = cases
                    .iter()
                    .map(|&(_, a, b)| {
                        calls
                            .iter()
                            .filter(|(l, _)| (a..=b).contains(l))
                            .map(|(_, t)| t)
                            .collect()
                    })
                    .collect();
                let mut cases_of: HashMap<&String, usize> = HashMap::new();
                for t in per.iter().flatten() {
                    *cases_of.entry(t).or_default() += 1;
                }
                let (mut bound, mut several, mut none) = (BTreeSet::new(), 0, 0);
                for set in &per {
                    let own: Vec<&&String> = set.iter().filter(|t| cases_of[**t] == 1).collect();
                    match own.len() {
                        1 => {
                            bound.insert((**own[0]).clone());
                        }
                        0 => none += 1,
                        _ => several += 1,
                    }
                }
                let label = format!("commands of bin {bin} ({file}:{line})");
                if several + none > 0 {
                    cx.omissions.push(format!(
                        "{label}: of {} string cases, {several} call more than one project function of their own and {none} none: not bound",
                        cases.len()
                    ));
                }
                bind(&mut cx, label, &languages[&file], bound, groups);
            }
        }
    }
    commands(&mut cx, languages, groups)?;
    api::go(&mut cx, languages, groups)?;
    api::python(&mut cx, languages, groups)?;
    if !cx.reassigned.is_empty() {
        let shown: Vec<String> = cx
            .reassigned
            .iter()
            .map(|id| super::display_target(id))
            .collect();
        cx.omissions.push(format!(
            "exports and commands: {} function(s) that may be assigned again after their declaration: not members: {}",
            shown.len(),
            super::listed(&shown)
        ));
    }
    Ok((cx.omissions, cx.outside))
}

/// The command groups of the TS/JS files in scope that may register commands (their text names commander, yargs or
/// argv): each set of bindings one mechanism makes, its handlers resolved to the one project function of the file's
/// package they name.
fn commands(
    cx: &mut Cx,
    languages: &HashMap<String, String>,
    groups: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<()> {
    let mut files: Vec<String> = cx
        .known
        .iter()
        .filter(|f| (cx.inputs.scope)(f) && (cx.inputs.is_test)(f).is_none())
        .cloned()
        .collect();
    files.sort();
    for file in files {
        let Some(raw) = (cx.inputs.read)(&file) else {
            continue;
        };
        if !["commander", "yargs", "argv"]
            .iter()
            .any(|w| raw.contains(w))
        {
            continue;
        }
        let Some(text) = cx.text(&file, "commands are")? else {
            continue;
        };
        let facts = parse(&file, &text, cli::facts);
        if facts.without_handler + facts.dynamic > 0 {
            cx.omissions.push(format!(
                "{file}: {} command registration(s) bind no handler in their own call chain and {} have a computed name or a module form: not bound",
                facts.without_handler, facts.dynamic
            ));
        }
        if facts.added > 0 {
            cx.omissions.push(format!(
                "{file}: {} command(s) given to .addCommand are not built in the file with one static name and one handler: not bound",
                facts.added
            ));
        }
        for (map, line) in &facts.unread {
            cx.omissions.push(format!(
                "{file}: {map} (line {line}) is indexed by command-line input but is not one const object literal: no command group"
            ));
        }
        for (map, line) in &facts.mutated {
            cx.omissions.push(format!(
                "{file}: object map {map} is indexed by command-line input and may be written to after its declaration (line {line}): no command group"
            ));
        }
        if facts.sets.is_empty() {
            continue;
        }
        let symbols = cx.store.list_symbols(Some(&file))?;
        let mut refs: HashMap<(i64, i64), BTreeSet<String>> = HashMap::new();
        for s in &symbols {
            for r in cx.store.refs_from(&s.id)? {
                refs.entry((r.range.start_line, r.range.start_col))
                    .or_default()
                    .insert(r.to_id);
            }
        }
        let home = cx.owner(&file);
        for set in facts.sets {
            let label = format!("commands of {} ({file}:{})", set.via, set.line);
            // another file that uses an exported map may write to it
            if let Some(map) = &set.map {
                let id = skim_core::model::symbol_id(&file, map);
                let elsewhere = cx.store.refs_to(&id)?.into_iter().find(|r| {
                    let from = file_of(&r.from_id);
                    from != file && r.kind != "import" && (cx.inputs.is_test)(from).is_none()
                });
                if let Some(r) = elsewhere {
                    cx.omissions.push(format!(
                        "{label}: used in {}:{}, which may write to it: no command group",
                        file_of(&r.from_id),
                        r.range.start_line
                    ));
                    continue;
                }
            }
            let (mut bound, mut inline, mut unresolved, mut foreign) = (BTreeSet::new(), 0, 0, 0);
            let mut placed = 0;
            for b in &set.bindings {
                let found: Vec<String> = match &b.handler {
                    _ if b.command.is_empty() => vec![],
                    cli::Handler::Named(l, c) => {
                        let mut f = Vec::new();
                        for t in refs.get(&(*l, *c)).into_iter().flatten() {
                            if cx.function(t)?.is_some() {
                                f.push(t.clone());
                            }
                        }
                        f
                    }
                    cli::Handler::Inline(l, c) => {
                        let at: Vec<String> = symbols
                            .iter()
                            .filter(|s| {
                                (s.range.start_line, s.range.start_col) == (*l, *c)
                                    && FUNCTION_KINDS.contains(&s.kind.as_str())
                            })
                            .map(|s| s.id.clone())
                            .collect();
                        if at.is_empty() {
                            inline += 1;
                            continue;
                        }
                        at
                    }
                    cli::Handler::Other => vec![],
                };
                match found.as_slice() {
                    [id] if cx.owner(file_of(id)) == home => {
                        placed += 1;
                        bound.insert(id.clone());
                    }
                    [_] => foreign += 1,
                    _ => unresolved += 1,
                }
            }
            let n = set.bindings.len();
            if set.table && placed < n {
                cx.omissions.push(format!(
                    "{label}: indexed by command-line input, but {} of {n} values are not one project function of its package: no command group",
                    n - placed
                ));
                continue;
            }
            if inline + unresolved + foreign > 0 {
                cx.omissions.push(format!(
                    "{label}: of {n} commands, {inline} have an inline handler that is no symbol, {unresolved} a handler that is not one project function and {foreign} one from another package: not members"
                ));
            }
            bind(cx, label, &languages[&file], bound, groups);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::contract;

    #[test]
    fn a_contract_drops_parameter_names_and_keeps_types_type_parameters_and_the_result() {
        assert_eq!(
            contract("(name: string, opts?: { on: (x: number) => void; }) => Promise<number>")
                .as_deref(),
            Some("(string, ?{ on: (x: number) => void; }) => Promise<number>")
        );
        assert_eq!(
            contract("<T extends (a: string) => void>(f: T, ...rest: string[]) => T").as_deref(),
            Some("<T extends (a: string) => void>(T, ...string[]) => T")
        );
        assert_eq!(
            contract("(name:\u{a0}string) => void").as_deref(),
            Some("(string) => void")
        );
        assert_eq!(contract("() => void"), None);
        assert_eq!(contract(""), None);
    }
}
