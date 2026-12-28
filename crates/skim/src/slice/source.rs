//! Source access for slices (src/slice/source.ts): snippets from the indexed files, and the statement-level analyses
//! (TS/JS through the compiler project, loaded on first use; the tree-sitter statement languages through their
//! grammars). Other languages return nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::deps::Delivery;
use super::go_args;
use super::stmt::{CallSite, CallValues, Condition, FlowNode, IntraSlice, Statements, Unit};
use super::stmt_syntax::{definition_node, syntax_unit};
use super::stmt_ts::ts_unit;
use super::syntax_lang::is_statement_language;
use crate::cite::{Sources, stale};
use crate::error::Result;
use crate::extract::program::Project;
use crate::lang::{self, language_of};
use crate::store::Store;
use crate::workspace::{Workspace, discover_files};
use skim_core::js;
use skim_core::model::{EffectFact, SymbolFact};
use skim_core::output::packet::{Basis, Citation};
use tsrs_ast::SourceFile;
use tsrs_core::P;
use tsrs_core::arena::Region;

/// Caveat for symbols whose language has no statement-level analysis.
pub const NO_STATEMENTS_CAVEAT: &str = "statement slices and flow maps cover TS/JS, Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart and C/C++: this file is analyzed at syntax level (symbols, imports, calls through scopes)";

/// Calls on a line of a symbol, by symbol id and line.
type Sites = HashMap<(String, usize), Rc<Vec<CallSite>>>;

type Loaded = (
    HashMap<String, Rc<Project>>,
    HashMap<String, Rc<Unit>>,
    Sites,
);

/// The most compiler projects and statement units a Compiler keeps between requests; a request that leaves more
/// keeps nothing, so what is held after it is bounded however large the workspace is.
pub const MAX_KEPT_PROJECTS: usize = 8;
pub const MAX_KEPT_UNITS: usize = 4096;

type Key = (String, u64);

/// Compiler projects and statement units kept between the requests of one worker, for one (root, index generation): a
/// long-lived server reloads them only after the indexed facts change, and drops them when idle (clear). The objects
/// are not Send, so a Compiler lives on the thread of the worker that made it and is handed to each request by
/// reference; nothing global holds them.
#[derive(Default)]
pub struct Compiler {
    kept: RefCell<Option<(Key, Loaded)>>,
}

impl Compiler {
    /// What is kept now: (projects, statement units).
    pub fn retained(&self) -> (usize, usize) {
        self.kept
            .borrow()
            .as_ref()
            .map_or((0, 0), |(_, l)| (l.0.len(), l.1.len()))
    }

    /// Drops everything kept; what it held is returned.
    pub fn clear(&self) -> (usize, usize) {
        let held = self.retained();
        *self.kept.borrow_mut() = None;
        held
    }

    fn take(&self, key: &Key) -> Loaded {
        match self.kept.borrow_mut().take() {
            Some((have, loaded)) if have == *key => loaded,
            _ => Loaded::default(),
        }
    }

    fn put(&self, key: Key, loaded: Loaded) {
        let fits = loaded.0.len() <= MAX_KEPT_PROJECTS && loaded.1.len() <= MAX_KEPT_UNITS;
        *self.kept.borrow_mut() = fits.then_some((key, loaded));
    }
}

pub struct SourceView<'w> {
    pub workspace: &'w Workspace,
    keep: Option<(Key, &'w Compiler)>,
    projects: RefCell<HashMap<String, Rc<Project>>>,
    sources: Sources<'w>,
    units: RefCell<HashMap<String, Rc<Unit>>>,
    /// TS/JS statement units from a parse of the indexed text alone, without the compiler (outline).
    outlines: RefCell<HashMap<String, Rc<Unit>>>,
    /// The TS/JS file last parsed for an outline, in the region that holds it.
    script: RefCell<Option<(String, P<SourceFile>, Region)>>,
    /// The tree-sitter file last parsed for a symbol: the symbols of a file are mostly read one after another.
    tree: RefCell<Option<(String, Rc<lang::tree::Tree>)>>,
    /// What the flow graph says of the calls on a line of a symbol, derived when a path first goes through it.
    sites: RefCell<Sites>,
    /// Call-site summaries derived so far (a path through the same call again derives none).
    pub derived: std::cell::Cell<usize>,
    /// Calls of loaded() so far (a cached check loads no compiler project).
    pub loads: std::cell::Cell<usize>,
}

/// The calls not nested in another call of the list.
fn outermost<'u>(calls: &[&'u super::stmt::Call]) -> Vec<&'u super::stmt::Call> {
    calls
        .iter()
        .copied()
        .filter(|c| {
            !calls
                .iter()
                .any(|o| !std::ptr::eq(*o, *c) && o.start <= c.start && c.end <= o.end)
        })
        .collect()
}

impl Drop for SourceView<'_> {
    fn drop(&mut self) {
        if let Some((key, compiler)) = self.keep.take() {
            compiler.put(
                key,
                (
                    std::mem::take(&mut *self.projects.borrow_mut()),
                    std::mem::take(&mut *self.units.borrow_mut()),
                    std::mem::take(&mut *self.sites.borrow_mut()),
                ),
            );
        }
    }
}

impl<'w> SourceView<'w> {
    /// A view of the workspace whose source text is checked against the index in store.
    pub fn new(workspace: &'w Workspace, store: &'w Store) -> Self {
        SourceView {
            workspace,
            keep: None,
            projects: RefCell::default(),
            sources: Sources::new(workspace, store),
            units: RefCell::default(),
            outlines: RefCell::default(),
            script: RefCell::default(),
            tree: RefCell::default(),
            sites: RefCell::default(),
            derived: Default::default(),
            loads: Default::default(),
        }
    }

    /// A view that takes the projects and units the compiler kept for the same root and generation, and hands its own
    /// back when dropped.
    pub fn kept(
        workspace: &'w Workspace,
        store: &'w Store,
        generation: u64,
        compiler: &'w Compiler,
    ) -> Self {
        let key = (workspace.root.clone(), generation);
        let (projects, units, sites) = compiler.take(&key);
        let mut view = Self::new(workspace, store);
        view.keep = Some((key, compiler));
        *view.projects.get_mut() = projects;
        *view.units.get_mut() = units;
        *view.sites.get_mut() = sites;
        view
    }

    /// The text of an indexed file, verified against the index.
    pub fn indexed(&self, file: &str) -> Result<Rc<crate::cite::Text>> {
        self.sources.indexed(file)
    }

    /// Lines start..=end of an indexed file, verified against the index.
    pub fn cite(&self, file: &str, start: usize, end: usize) -> Result<Citation> {
        self.sources.cite(file, start, end)
    }

    /// Lines start..=end of a symbol's file, verified against the index, once the text declares the symbol there.
    pub fn cite_symbol(&self, symbol: &SymbolFact, start: usize, end: usize) -> Result<Citation> {
        self.sources.declares(symbol)?;
        self.sources.cite(&symbol.file, start, end)
    }

    /// The TypeScript project owning a file, loaded once per workspace project.
    pub(crate) fn loaded(&self, file: &str) -> std::result::Result<Rc<Project>, String> {
        self.loads.set(self.loads.get() + 1);
        let wp = self
            .workspace
            .project_of(file)
            .ok_or_else(|| format!("no workspace project owns {file}"))?;
        if let Some(p) = self.projects.borrow().get(&wp.name) {
            return Ok(p.clone());
        }
        let project = Rc::new(Project::load(wp, &discover_files(self.workspace, wp)?)?);
        self.projects
            .borrow_mut()
            .insert(wp.name.clone(), project.clone());
        Ok(project)
    }

    /// Drops the compiler projects and statement units (the largest memory skim holds); later reads load them again.
    pub fn release(&self) {
        self.projects.borrow_mut().clear();
        self.units.borrow_mut().clear();
        self.outlines.borrow_mut().clear();
        *self.script.borrow_mut() = None;
        *self.tree.borrow_mut() = None;
        self.sites.borrow_mut().clear();
    }

    /// True when the file has statement-level analyses.
    pub fn has_statements(&self, file: &str) -> bool {
        let l = language_of(file);
        lang::is_typescript_family(l) || is_statement_language(l)
    }

    /// The statement unit of a symbol; None for languages without statement analysis and for a function declared
    /// without a body (a Rust extern or trait signature, a Go or TS interface method).
    /// The statement unit is built from the text the index holds: a file changed since is stale.
    pub fn unit(&self, symbol: &SymbolFact) -> Result<Option<Rc<Unit>>> {
        if let Some(u) = self.units.borrow().get(&symbol.id) {
            return Ok(Some(u.clone()));
        }
        self.sources.declares(symbol)?;
        let l = language_of(&symbol.file);
        let unit = if lang::is_typescript_family(l) {
            // the file on disk and the text the program read are both the indexed text
            let want = self.sources.indexed(&symbol.file)?;
            let Basis::Indexed {
                source_hash: want, ..
            } = &want.basis
            else {
                return Err(stale(&symbol.file, "is not in the index"));
            };
            let project = self.loaded(&symbol.file)?;
            let sf = project.source_file(&symbol.file)?;
            if project.source_hash(&symbol.file)?.as_ref() != Some(want) {
                return Err(stale(&symbol.file, "changed since it was indexed"));
            }
            let mut checker = project.checker(&symbol.file)?;
            match ts_unit(sf, symbol, Some(&mut checker))? {
                Some(u) => u,
                None => return Ok(None),
            }
        } else if let Some(name) = l.filter(|n| is_statement_language(Some(n))) {
            let tree = self.tree_of(name, symbol)?;
            match syntax_unit(name, tree.root(), symbol)? {
                Some(u) => u,
                None => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        let unit = Rc::new(unit);
        self.units
            .borrow_mut()
            .insert(symbol.id.clone(), unit.clone());
        Ok(Some(unit))
    }

    /// The statement unit of a symbol for what needs no bindings (its statements, calls and conditions): a TS/JS unit
    /// comes from one parse of the indexed text, without loading the compiler project, unless the bound unit is
    /// already built; other languages have only the one unit.
    fn outline(&self, symbol: &SymbolFact) -> Result<Option<Rc<Unit>>> {
        if !lang::is_typescript_family(language_of(&symbol.file)) {
            return self.unit(symbol);
        }
        for kept in [&self.units, &self.outlines] {
            if let Some(u) = kept.borrow().get(&symbol.id) {
                return Ok(Some(u.clone()));
            }
        }
        self.sources.declares(symbol)?;
        let mut last = self.script.borrow_mut();
        if last.as_ref().is_none_or(|(f, ..)| *f != symbol.file) {
            let text = self.sources.indexed(&symbol.file)?;
            let region = Region::new_scratch(64 << 10);
            let scratch = region.enter_scratch();
            // the parser wants an absolute name; the logical path under a root gives its script kind
            let name = format!("/{}", symbol.file);
            let sf = tsrs_parser::parse_source_file(
                tsrs_ast::SourceFileParseOptions {
                    file_name: name.clone(),
                    path: tsrs_core::tspath::Path::new(name.as_str()),
                    ..Default::default()
                },
                &text.text,
                tsrs_core::ensure_script_kind_from_file_name(&name),
            );
            drop(scratch);
            *last = Some((symbol.file.clone(), sf, region));
        }
        let (_, sf, region) = last.as_ref().expect("parsed above");
        let _scratch = region.enter_scratch();
        let Some(unit) = ts_unit(*sf, symbol, None)?.map(Rc::new) else {
            return Ok(None);
        };
        self.outlines
            .borrow_mut()
            .insert(symbol.id.clone(), unit.clone());
        Ok(Some(unit))
    }

    fn with<T>(
        &self,
        symbol: &SymbolFact,
        f: impl FnOnce(&Statements) -> std::result::Result<T, String>,
    ) -> Result<Option<T>> {
        let Some(unit) = self.unit(symbol)? else {
            return Ok(None);
        };
        let st = Statements::new(&unit);
        Ok(f(&st).map(Some)?)
    }

    /// Statement-level backward slice of an effect's call site; None without statement analysis.
    pub fn effect_slice(
        &self,
        symbol: &SymbolFact,
        effect: &EffectFact,
    ) -> Result<Option<IntraSlice>> {
        let (line, col) = (
            effect.call_site.start_line as usize,
            effect.call_site.start_col as usize,
        );
        self.with(symbol, |st| {
            let call = st
                .calls_at(line, Some(col))
                .into_iter()
                .next()
                .ok_or_else(|| {
                    format!("no call at {}:{line}:{col}; re-run skim index", symbol.file)
                })?;
            Ok(st.intra_slice(call))
        })
    }

    /// Statement-level backward slices of the outermost calls starting on a line inside the symbol.
    pub fn line_slices(&self, symbol: &SymbolFact, line: usize) -> Result<Vec<IntraSlice>> {
        Ok(self
            .with(symbol, |st| {
                Ok(outermost(&st.calls_at(line, None))
                    .into_iter()
                    .map(|c| st.intra_slice(c))
                    .collect())
            })?
            .unwrap_or_default())
    }

    /// Conditions deciding whether the first call on a line of the symbol runs; empty when no call starts there.
    pub fn conditions(&self, symbol: &SymbolFact, line: usize) -> Result<Vec<Condition>> {
        Ok(self
            .with(symbol, |st| {
                Ok(st
                    .calls_at(line, None)
                    .first()
                    .map(|c| st.conditions_of(c))
                    .unwrap_or_default())
            })?
            .unwrap_or_default())
    }

    /// Values the arguments of the outermost calls starting on a line are built from (of the call at col, when
    /// given), merged; None without statement analysis or without a call there.
    pub fn call_values(
        &self,
        symbol: &SymbolFact,
        line: usize,
        col: Option<usize>,
    ) -> Result<Option<CallValues>> {
        Ok(self
            .with(symbol, |st| {
                let calls = outermost(&st.calls_at(line, col));
                if calls.is_empty() {
                    return Ok(None);
                }
                let all: Vec<CallValues> = calls.into_iter().map(|c| st.call_values(c)).collect();
                // Maps keyed by access and binding, and by line: the last value wins, the first key keeps its place
                let mut values: Vec<(String, super::stmt::CallValue)> = Vec::new();
                for v in all.iter().flat_map(|v| &v.values) {
                    let key = format!("{}\0{:?}", v.access, v.binding);
                    match values.iter_mut().find(|(k, _)| *k == key) {
                        Some(e) => e.1 = v.clone(),
                        None => values.push((key, v.clone())),
                    }
                }
                let mut defs: Vec<super::stmt::Definition> = Vec::new();
                for d in all.iter().flat_map(|v| &v.definitions) {
                    match defs.iter_mut().find(|x| x.start_line == d.start_line) {
                        Some(e) => *e = d.clone(),
                        None => defs.push(d.clone()),
                    }
                }
                let binding = |b: &Option<String>| b.clone().unwrap_or_else(|| "null".into());
                let mut values: Vec<_> = values.into_iter().map(|(_, v)| v).collect();
                values.sort_by(|a, b| {
                    js::cmp_utf16(&a.access, &b.access).then_with(|| {
                        if js::cmp_utf16(&binding(&a.binding), &binding(&b.binding)).is_lt() {
                            std::cmp::Ordering::Less
                        } else {
                            std::cmp::Ordering::Greater
                        }
                    })
                });
                defs.sort_by_key(|d| d.start_line);
                Ok(Some(CallValues {
                    values,
                    definitions: defs,
                }))
            })?
            .flatten())
    }

    /// Values each bound argument of the call at a position is built from, in bind order, with the argument's text;
    /// None without statement analysis, without a call there, or when its arguments show no list of bound values.
    pub fn bind_values(
        &self,
        symbol: &SymbolFact,
        line: usize,
        col: usize,
    ) -> Result<Option<Vec<(String, CallValues)>>> {
        Ok(self
            .with(symbol, |st| {
                Ok(st
                    .calls_at(line, Some(col))
                    .into_iter()
                    .next()
                    .and_then(|c| st.bind_values(c))
                    .map(|v| v.into_iter().map(|(b, x)| (b.text.clone(), x)).collect()))
            })?
            .flatten())
    }

    /// The parameter slots of callee filled by the arguments of its call on a line of caller whose values keep accepts;
    /// None without statement analysis of either, unless exactly one call on the line names callee with positional
    /// arguments no more than it takes, or when its receiver is unclear.
    pub fn arg_slots(
        &self,
        caller: &SymbolFact,
        line: usize,
        callee: &SymbolFact,
        keep: &dyn Fn(&CallValues) -> bool,
    ) -> Result<Option<std::collections::BTreeSet<usize>>> {
        let Some(unit) = self.unit(callee)? else {
            return Ok(None);
        };
        let offset = match unit.receiver {
            super::stmt::Receiver::Absent => 0,
            super::stmt::Receiver::First => 1,
            super::stmt::Receiver::Unclear => return Ok(None),
        };
        Ok(self
            .with(caller, |st| {
                let mut found = st
                    .calls_at(line, None)
                    .into_iter()
                    .filter(|c| super::deps::called_name(&c.callee) == callee.name);
                let (Some(call), None) = (found.next(), found.next()) else {
                    return Ok(None);
                };
                let Some(args) = st.arg_values(call) else {
                    return Ok(None);
                };
                if args.len() + offset > unit.slot_count() {
                    return Ok(None);
                }
                Ok(Some(
                    args.iter()
                        .enumerate()
                        .filter(|(_, v)| keep(v))
                        .map(|(i, _)| i + offset)
                        .collect(),
                ))
            })?
            .flatten())
    }

    /// What a delivery reaches in a callee when the caller calls it on a line: the parameter slots the call's
    /// arguments feed from it, composed through the arguments of that call. The call-site summary of the caller is
    /// derived from its flow graph on the first path that goes through the line and kept for every other path; no
    /// work is done for an unknown delivery or a callee without statement analysis.
    pub fn deliver(
        &self,
        from: &Delivery,
        caller: &SymbolFact,
        line: usize,
        callee: &SymbolFact,
    ) -> Result<Delivery> {
        if *from == Delivery::Unknown {
            return Ok(Delivery::Unknown);
        }
        let Some(callee_unit) = self.unit(callee)? else {
            return Ok(Delivery::Unknown);
        };
        let key = (caller.id.clone(), line);
        let kept = self.sites.borrow().get(&key).cloned();
        let sites = match kept {
            Some(s) => s,
            None => {
                let Some(sites) = self.with(caller, |st| Ok(st.call_sites_at(line)))? else {
                    return Ok(Delivery::Unknown);
                };
                self.derived.set(self.derived.get() + 1);
                let sites = Rc::new(sites);
                self.sites.borrow_mut().insert(key, sites.clone());
                sites
            }
        };
        Ok(from.into_callee(&sites, &callee.name, &callee_unit))
    }

    /// The calls a symbol makes of each (line, callee name) (their callee text is the name or ends with .name): each
    /// call's text and the conditions deciding whether it runs, without their slices (Statements::deciders_of), so a
    /// TS/JS symbol needs no compiler project (outline). Empty without statement analysis or without such a call.
    #[allow(clippy::type_complexity)]
    pub fn calls_on_lines(
        &self,
        symbol: &SymbolFact,
        wanted: &[(usize, &str)],
    ) -> Result<Vec<Vec<(String, Vec<Condition>)>>> {
        let Some(unit) = self.outline(symbol)? else {
            return Ok(vec![Vec::new(); wanted.len()]);
        };
        let st = Statements::new(&unit);
        Ok(wanted
            .iter()
            .map(|(line, name)| {
                let dotted = format!(".{name}");
                st.calls_at(*line, None)
                    .into_iter()
                    .filter(|c| c.callee == *name || c.callee.ends_with(&dotted))
                    .map(|c| (c.text.clone(), st.deciders_of(c)))
                    .collect()
            })
            .collect())
    }

    /// The arguments of the calls a Go function makes, each by (line, callee name) (slice::go_args), from one parse of
    /// the indexed text; None for a function declared without a body.
    pub fn go_calls(
        &self,
        symbol: &SymbolFact,
        wanted: &[(usize, &str)],
    ) -> Result<Option<Vec<std::result::Result<Vec<go_args::Arg>, go_args::Gap>>>> {
        let tree = self.tree_of("go", symbol)?;
        Ok(definition_node("go", tree.root(), symbol)?.map(|f| go_args::calls(f, wanted)))
    }

    /// The parse of a symbol's file from its indexed text, after the text declares the symbol.
    fn tree_of(&self, language: &str, symbol: &SymbolFact) -> Result<Rc<lang::tree::Tree>> {
        self.sources.declares(symbol)?;
        if let Some((_, t)) = self
            .tree
            .borrow()
            .as_ref()
            .filter(|(f, _)| *f == symbol.file)
        {
            return Ok(t.clone());
        }
        let text = self.sources.indexed(&symbol.file)?;
        let tree = Rc::new(lang::tree::parse(language, &text.text)?);
        *self.tree.borrow_mut() = Some((symbol.file.clone(), tree.clone()));
        Ok(tree)
    }

    /// The parameter slots of a Go function or method (slice::go_args::params); None for a parameter type go_args does
    /// not know.
    pub fn go_params(&self, symbol: &SymbolFact) -> Result<Option<Vec<go_args::Param>>> {
        Ok(self
            .go_declaration(symbol, |f, above| {
                let mut params = go_args::params(f)?;
                for p in &mut params {
                    if let go_args::Type::Named { line, .. } = &mut p.ty {
                        *line = line.checked_add_signed(above)?;
                    }
                }
                Some(params)
            })?
            .flatten())
    }

    /// Reads a Go function, method or interface method from a parse of its declaration alone, not of its file, when it
    /// stands on lines of its own; f gets the node and what to add to its lines for the file's.
    pub fn go_declaration<T>(
        &self,
        symbol: &SymbolFact,
        f: impl FnOnce(crate::lang::tree::Node, isize) -> T,
    ) -> Result<Option<T>> {
        self.sources.declares(symbol)?;
        let text = self.sources.indexed(&symbol.file)?;
        let (start, end) = (
            symbol.range.start_line as usize,
            symbol.range.end_line as usize,
        );
        let own = text
            .lines
            .get(start - 1..end)
            .map(|l| l.join("\n"))
            .unwrap_or_default();
        // the declaration that starts on a row at the symbol's column
        fn at<'t>(
            root: lang::tree::Node<'t>,
            row: usize,
            col: i64,
        ) -> Option<lang::tree::Node<'t>> {
            root.descendants_of_type(&["function_declaration", "method_declaration", "method_elem"])
                .into_iter()
                .find(|n| {
                    let p = n.start_pos();
                    p.row == row && p.column as i64 + 1 == col
                })
        }
        let col = symbol.range.start_col;
        for (head, tail) in [
            ("package p\n", "\n"),
            ("package p\ntype p interface {\n", "\n}\n"),
        ] {
            let above = head.matches('\n').count();
            let tree = lang::tree::parse("go", &format!("{head}{own}{tail}"))?;
            let root = tree.root();
            if root.has_error() {
                continue;
            }
            if let Some(n) = at(root, above, col) {
                return Ok(Some(f(n, start as isize - above as isize - 1)));
            }
        }
        let tree = lang::tree::parse("go", &text.text)?;
        if let Some(n) = at(tree.root(), start - 1, col) {
            return Ok(Some(f(n, 0)));
        }
        Ok(definition_node("go", tree.root(), symbol)?.map(|n| f(n, 0)))
    }

    /// Text of one line of an indexed file, verified; "" past its end.
    pub fn line(&self, file: &str, n: usize) -> Result<String> {
        self.sources.line(file, n)
    }

    pub fn flow(&self, symbol: &SymbolFact) -> Result<Vec<FlowNode>> {
        Ok(self
            .with(symbol, |st| Ok(st.flow_map()))?
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::stmt::json;
    use super::*;
    use crate::tmpdir::TmpDir;
    use skim_core::js::Value;

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            if e.file_name() == ".skim" {
                continue;
            }
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if e.file_type().unwrap().is_dir() {
                copy_dir(&src, &dst);
            } else {
                std::fs::copy(&src, &dst).unwrap();
            }
        }
    }

    /// Objects with sorted keys: the reference's object spreads order fields differently from the struct order.
    fn canon(v: &Value) -> String {
        fn go(v: &Value) -> Value {
            match v {
                Value::Array(a) => Value::Array(a.iter().map(go).collect()),
                Value::Object(o) => {
                    let mut kv: Vec<(String, Value)> = o.iter().map(|(k, v)| (k, go(v))).collect();
                    kv.sort_by(|a, b| a.0.cmp(&b.0));
                    Value::Object(kv.into_iter().collect())
                }
                other => other.clone(),
            }
        }
        go(v).to_json()
    }

    /// The unit with the key of every read of "module" masked: TypeScript 7 binds the CommonJS module variable to
    /// the source file, TypeScript 5 to the first module.exports access, so in a module unit TypeScript 5 has it
    /// local and TypeScript 7 bound outside (the accepted commonjs-js delta class J1, counted exactly).
    fn commonjs_module(v: &Value) -> Value {
        match v {
            Value::Array(a) => Value::Array(a.iter().map(commonjs_module).collect()),
            Value::Object(o) => {
                let module = o.get("name").and_then(Value::as_str) == Some("module")
                    && o.get("access").is_some();
                Value::Object(
                    o.iter()
                        .map(|(k, x)| {
                            (
                                k.clone(),
                                if module && k == "key" {
                                    Value::str("<module>".to_string())
                                } else {
                                    commonjs_module(x)
                                },
                            )
                        })
                        .collect(),
                )
            }
            other => other.clone(),
        }
    }

    fn opt_js(v: Option<CallValues>) -> String {
        v.map_or_else(|| "null".into(), |v| v.to_js().to_json())
    }

    /// The statement unit of every symbol with statement analysis in the repository fixtures and corpus (TS/JS and
    /// the tree-sitter languages), its flow map, every call's slice, conditions and values, and the SourceView line
    /// queries, against the reference (tests/fixtures/stmt-units.json from $S/yp/unitgen.ts).
    #[test]
    fn statement_units_match_reference() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = js::parse_json(include_str!("../../tests/fixtures/stmt-units.json")).unwrap();
        let mut failures = Vec::new();
        let (mut checked, mut ts, mut outlined) = (0, 0, 0);
        let mut commonjs = Vec::new();
        for (dir, entries) in fixture.as_object().unwrap().iter() {
            let _guard = TmpDir::new(&format!("units-{}", dir.replace('/', "-")));
            let tmp = _guard.to_path_buf();
            copy_dir(&repo.join(&dir), &tmp);
            let ws = crate::workspace::load_workspace(tmp.to_str().unwrap()).unwrap();
            let store = crate::store::open_database(":memory:").unwrap();
            crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
            let view = SourceView::new(&ws, &store);
            let outlines = SourceView::new(&ws, &store);
            for e in entries.as_array().unwrap() {
                let o = e.as_object().unwrap();
                let symbol = skim_core::model::from_js::symbol(o.get("symbol").unwrap());
                assert!(view.has_statements(&symbol.file));
                checked += 1;
                if lang::is_typescript_family(language_of(&symbol.file)) {
                    ts += 1;
                }
                let tag = format!("{dir} {}", symbol.id);
                let unit = match view.unit(&symbol) {
                    Err(err) => {
                        if o.get("error").and_then(Value::as_str) != Some(err.to_string().as_str())
                        {
                            failures.push(format!("{tag}: error {err} want {:?}", o.get("error")));
                        }
                        continue;
                    }
                    Ok(Some(u)) => u,
                    // declared without a body or value
                    Ok(None) => {
                        if !matches!(o.get("unit"), Some(Value::Null)) {
                            failures.push(format!("{tag}: no unit"));
                        }
                        continue;
                    }
                };
                if let Some(want) = o.get("error") {
                    failures.push(format!("{tag}: no error, want {}", want.to_json()));
                    continue;
                }
                let mut got = json::unit_js(&unit);
                if let Value::Object(m) = &mut got {
                    *m = m
                        .iter()
                        .filter(|(k, _)| k != "text")
                        .map(|(k, v)| (k, v.clone()))
                        .collect();
                }
                let want = o.get("unit").unwrap();
                if canon(&got) != canon(want)
                    && canon(&commonjs_module(&got)) == canon(&commonjs_module(want))
                {
                    commonjs.push(tag);
                    continue;
                }
                if canon(&got) != canon(want) {
                    let (w, g) = (canon(want), canon(&got));
                    let at = w
                        .bytes()
                        .zip(g.bytes())
                        .position(|(a, b)| a != b)
                        .unwrap_or(0)
                        .saturating_sub(300);
                    failures.push(format!(
                        "{tag}: unit\n  want {}\n  got  {}",
                        &w[at..(at + 600).min(w.len())],
                        &g[at..(at + 600).min(g.len())]
                    ));
                    continue;
                }
                let st = Statements::new(&unit);
                if lang::is_typescript_family(language_of(&symbol.file)) {
                    // the outline, from the text alone, has the bound unit's calls and conditions
                    let outline = outlines.outline(&symbol).unwrap().unwrap();
                    let ot = Statements::new(&outline);
                    let shape = |st: &Statements, deps: bool| -> Vec<String> {
                        st.calls()
                            .into_iter()
                            .map(|c| {
                                let conditions = if deps {
                                    st.conditions_of(c)
                                } else {
                                    st.deciders_of(c)
                                };
                                let conditions: Vec<String> = conditions
                                    .into_iter()
                                    .map(|x| {
                                        Condition {
                                            deps: Vec::new(),
                                            ..x
                                        }
                                        .to_js()
                                        .to_json()
                                    })
                                    .collect();
                                format!("{} {} {} {} {conditions:?}", c.start, c.end, c.col, c.text)
                            })
                            .collect()
                    };
                    if shape(&st, true) != shape(&ot, false) {
                        failures.push(format!("{tag}: outline calls or conditions differ"));
                    }
                    outlined += 1;
                }
                let flow = Value::Array(st.flow_map().iter().map(FlowNode::to_js).collect());
                if flow.to_json() != o.get("flow").unwrap().to_json() {
                    failures.push(format!("{tag}: flow"));
                }
                let calls = st.calls();
                let want_calls = o.get("calls").unwrap().as_array().unwrap();
                if calls.len() != want_calls.len() {
                    failures.push(format!(
                        "{tag}: {} calls, want {}",
                        calls.len(),
                        want_calls.len()
                    ));
                    continue;
                }
                for (call, c) in calls.into_iter().zip(want_calls) {
                    let c = c.as_object().unwrap();
                    let span = c.get("at").unwrap().as_array().unwrap();
                    let s = span[0].as_f64().unwrap() as usize;
                    assert_eq!(
                        (call.start, call.end),
                        (s, span[1].as_f64().unwrap() as usize),
                        "{tag} call order"
                    );
                    let conditions = Value::Array(
                        st.conditions_of(call)
                            .iter()
                            .map(Condition::to_js)
                            .collect(),
                    );
                    let (slice, values) = (
                        st.intra_slice(call).to_js().to_json(),
                        st.call_values(call).to_js().to_json(),
                    );
                    if slice != c.get("slice").unwrap().to_json()
                        || conditions.to_json() != c.get("conditions").unwrap().to_json()
                        || values != c.get("values").unwrap().to_json()
                    {
                        failures.push(format!(
                            "{tag}: call at {s}\n  want {} {} {}\n  got  {slice} {} {values}",
                            c.get("slice").unwrap().to_json(),
                            c.get("conditions").unwrap().to_json(),
                            c.get("values").unwrap().to_json(),
                            conditions.to_json()
                        ));
                    }
                }
                for l in o.get("lines").unwrap().as_array().unwrap() {
                    let l = l.as_object().unwrap();
                    let line = l.get("line").unwrap().as_f64().unwrap() as usize;
                    let first = l.get("first").unwrap().as_f64().unwrap() as usize;
                    let slices = Value::Array(
                        view.line_slices(&symbol, line)
                            .unwrap()
                            .iter()
                            .map(IntraSlice::to_js)
                            .collect(),
                    );
                    let conditions = Value::Array(
                        view.conditions(&symbol, line)
                            .unwrap()
                            .iter()
                            .map(Condition::to_js)
                            .collect(),
                    );
                    let got = [
                        slices.to_json(),
                        conditions.to_json(),
                        opt_js(view.call_values(&symbol, line, None).unwrap()),
                        opt_js(view.call_values(&symbol, line, Some(first)).unwrap()),
                    ];
                    let want = ["slices", "conditions", "values", "valuesAt"]
                        .map(|k| l.get(k).unwrap().to_json());
                    if got != want {
                        failures.push(format!(
                            "{tag}: line {line}\n  want {want:?}\n  got  {got:?}"
                        ));
                    }
                }
            }
            drop(view);
            assert_eq!(
                outlines.loads.get(),
                0,
                "{dir}: an outline loads no compiler project"
            );
        }
        assert_eq!((checked, ts), (690, 198));
        assert!(outlined > 0 && outlined <= ts, "{outlined}");
        assert_eq!(
            commonjs,
            [
                "bench/corpus/configs architecture/.dependency-cruiser.cjs#<module>",
                "bench/corpus/configs generic/.dependency-cruiser.cjs#<module>"
            ]
        );
        assert!(
            failures.is_empty(),
            "{} of {checked} differ:\n{}",
            failures.len(),
            failures
                .iter()
                .take(5)
                .map(|f| js::slice_utf16(f, 0, 3000))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
