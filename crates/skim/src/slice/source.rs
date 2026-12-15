//! Source access for slices (src/slice/source.ts): snippets from the indexed files, and the statement-level analyses
//! (TS/JS through the compiler project, loaded on first use; the tree-sitter statement languages through their
//! grammars). Other languages return nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::stmt::{CallValues, Condition, FlowNode, IntraSlice, Statements, Unit};
use super::stmt_syntax::syntax_unit;
use super::stmt_ts::ts_unit;
use super::syntax_lang::is_statement_language;
use crate::extract::program::Project;
use crate::js;
use crate::lang::{self, language_of};
use crate::model::{EffectFact, SymbolFact};
use crate::workspace::{Workspace, discover_files};

/// Caveat for symbols whose language has no statement-level analysis.
pub const NO_STATEMENTS_CAVEAT: &str = "statement slices and flow maps cover TS/JS, Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart and C/C++: this file is analyzed at syntax level (symbols, imports, calls through scopes)";

type Loaded = (HashMap<String, Rc<Project>>, HashMap<String, Rc<Unit>>);

thread_local! {
    /// Compiler projects and statement units kept between reads of one thread, keyed by (root, index generation): a
    /// long-lived server reloads them only after the indexed facts change.
    static KEPT: RefCell<Option<((String, u64), Loaded)>> = const { RefCell::new(None) };
}

pub struct SourceView<'w> {
    pub workspace: &'w Workspace,
    keep: Option<(String, u64)>,
    projects: RefCell<HashMap<String, Rc<Project>>>,
    texts: RefCell<HashMap<String, Rc<str>>>,
    units: RefCell<HashMap<String, Rc<Unit>>>,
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
        if let Some(key) = self.keep.take() {
            let loaded = (
                std::mem::take(&mut *self.projects.borrow_mut()),
                std::mem::take(&mut *self.units.borrow_mut()),
            );
            KEPT.with(|k| *k.borrow_mut() = Some((key, loaded)));
        }
    }
}

impl<'w> SourceView<'w> {
    pub fn new(workspace: &'w Workspace) -> Self {
        SourceView {
            workspace,
            keep: None,
            projects: RefCell::default(),
            texts: RefCell::default(),
            units: RefCell::default(),
            loads: Default::default(),
        }
    }

    /// A view that takes the projects and units this thread kept for the same root and generation, and keeps its own
    /// when dropped.
    pub fn kept(workspace: &'w Workspace, generation: u64) -> Self {
        let key = (workspace.root.clone(), generation);
        let (projects, units) = KEPT.with(|k| match k.borrow_mut().take() {
            Some((have, loaded)) if have == key => loaded,
            _ => Loaded::default(),
        });
        let mut view = Self::new(workspace);
        view.keep = Some(key);
        *view.projects.get_mut() = projects;
        *view.units.get_mut() = units;
        view
    }

    fn text(&self, file: &str) -> Rc<str> {
        if let Some(t) = self.texts.borrow().get(file) {
            return t.clone();
        }
        let text: Rc<str> = self
            .workspace
            .abs_path(file)
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
            .into();
        self.texts
            .borrow_mut()
            .insert(file.to_string(), text.clone());
        text
    }

    fn lines(&self, file: &str) -> Vec<String> {
        crate::re!(r"\r?\n")
            .split(&self.text(file))
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect()
    }

    /// Lines start..end of a file, each prefixed with its line number.
    pub fn snippet(&self, file: &str, start: usize, end: usize) -> String {
        let lines = self.lines(file);
        (start..=end.min(lines.len()))
            .map(|n| format!("{n}| {}", lines[n - 1]))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The TypeScript project owning a file, loaded once per workspace project.
    pub fn loaded(&self, file: &str) -> Result<Rc<Project>, String> {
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
    }

    /// True when the file has statement-level analyses.
    pub fn has_statements(&self, file: &str) -> bool {
        let l = language_of(file);
        lang::is_typescript_family(l) || is_statement_language(l.and_then(|l| l.name()))
    }

    /// The statement unit of a symbol; None for languages without statement analysis.
    pub fn unit(&self, symbol: &SymbolFact) -> Result<Option<Rc<Unit>>, String> {
        if let Some(u) = self.units.borrow().get(&symbol.id) {
            return Ok(Some(u.clone()));
        }
        let l = language_of(&symbol.file);
        let unit = if lang::is_typescript_family(l) {
            let project = self.loaded(&symbol.file)?;
            let sf = project.source_file(&symbol.file)?;
            let mut checker = project.checker(&symbol.file)?;
            ts_unit(sf, symbol, &mut checker)?
        } else if let Some(name) = l
            .and_then(|l| l.name())
            .filter(|n| is_statement_language(Some(n)))
        {
            let text = self.text(&symbol.file);
            let tree = lang::tree::parse(name, &text)?;
            syntax_unit(name, tree.root(), symbol)?
        } else {
            return Ok(None);
        };
        let unit = Rc::new(unit);
        self.units
            .borrow_mut()
            .insert(symbol.id.clone(), unit.clone());
        Ok(Some(unit))
    }

    fn with<T>(
        &self,
        symbol: &SymbolFact,
        f: impl FnOnce(&Statements) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let Some(unit) = self.unit(symbol)? else {
            return Ok(None);
        };
        let st = Statements::new(&unit);
        f(&st).map(Some)
    }

    /// Statement-level backward slice of an effect's call site; None without statement analysis.
    pub fn effect_slice(
        &self,
        symbol: &SymbolFact,
        effect: &EffectFact,
    ) -> Result<Option<IntraSlice>, String> {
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
    pub fn line_slices(&self, symbol: &SymbolFact, line: usize) -> Result<Vec<IntraSlice>, String> {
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
    pub fn conditions(&self, symbol: &SymbolFact, line: usize) -> Result<Vec<Condition>, String> {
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
    ) -> Result<Option<CallValues>, String> {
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
    ) -> Result<Option<Vec<(String, CallValues)>>, String> {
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

    /// Raw text of one line.
    pub fn line(&self, file: &str, n: usize) -> String {
        self.lines(file)
            .get(n.wrapping_sub(1))
            .cloned()
            .unwrap_or_default()
    }

    pub fn flow(&self, symbol: &SymbolFact) -> Result<Vec<FlowNode>, String> {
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
    use crate::js::Value;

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
        let (mut checked, mut ts) = (0, 0);
        let mut commonjs = Vec::new();
        for (dir, entries) in fixture.as_object().unwrap().iter() {
            let tmp = std::env::temp_dir().join(format!(
                "skim-units-{}-{}",
                std::process::id(),
                dir.replace('/', "-")
            ));
            let _ = std::fs::remove_dir_all(&tmp);
            copy_dir(&repo.join(&dir), &tmp);
            let ws = crate::workspace::load_workspace(tmp.to_str().unwrap()).unwrap();
            let view = SourceView::new(&ws);
            for e in entries.as_array().unwrap() {
                let o = e.as_object().unwrap();
                let symbol = crate::model::from_js::symbol(o.get("symbol").unwrap());
                assert!(view.has_statements(&symbol.file));
                checked += 1;
                if lang::is_typescript_family(language_of(&symbol.file)) {
                    ts += 1;
                }
                let tag = format!("{dir} {}", symbol.id);
                let unit = match view.unit(&symbol) {
                    Err(err) => {
                        if o.get("error").and_then(Value::as_str) != Some(err.as_str()) {
                            failures.push(format!("{tag}: error {err} want {:?}", o.get("error")));
                        }
                        continue;
                    }
                    Ok(u) => u.unwrap(),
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
            let _ = std::fs::remove_dir_all(&tmp);
        }
        assert_eq!((checked, ts), (690, 198));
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
