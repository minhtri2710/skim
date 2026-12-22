//! The exported API of Go and Python packages, from their structure. A Go package is a directory of non-test files
//! outside internal/, vendor/ and testdata/ whose package clause is not main: its exported functions and the exported
//! vars that alias a function of the same module (var Run = impl.Run). A Python package is a directory with an
//! __init__.py: the functions it defines or imports (from .x import f [as g], from .x import *, which follows x's
//! __all__), restricted to its literal __all__ when it has one, else to public names. Exports are grouped by a typed
//! contract (parameter and result types without names); an untyped Python parameter or result gives no contract.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::Cx;
use crate::lang::tree::{self, Node};
use crate::rules::metrics::FUNCTION_KINDS;

/// A Go func signature's contract: func(T1, ...T2) R. None without parameters or for text that is not one.
pub(super) fn go_contract(signature: &str) -> Option<String> {
    let (types, _) = super::super::go_parameters(signature)?;
    if types.is_empty() {
        return None;
    }
    let open = signature.find('(')?;
    let mut depth = 0i32;
    let mut close = None;
    for (i, b) in signature.bytes().enumerate().skip(open) {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let result = signature[close? + 1..].trim();
    Some(
        format!("func({}) {result}", types.join(", "))
            .trim_end()
            .to_string(),
    )
}

/// A Python def's contract: (T1, T2=, *T3) -> R from its annotations. None when a parameter or the result has no
/// annotation, or without parameters.
pub(super) fn python_contract(signature: &str) -> Option<String> {
    let open = signature.find('(')?;
    let (mut depth, mut from, mut close) = (0i32, open + 1, None);
    let mut params: Vec<&str> = Vec::new();
    for (i, b) in signature.bytes().enumerate().skip(open) {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    params.push(&signature[from..i]);
                    close = Some(i);
                    break;
                }
            }
            b',' if depth == 1 => {
                params.push(&signature[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    let result = signature[close? + 1..].trim().strip_prefix("->")?.trim();
    let mut shown = Vec::new();
    for p in params.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        if p == "*" || p == "/" {
            shown.push(p.to_string());
            continue;
        }
        let stars = &p[..p.len() - p.trim_start_matches('*').len()];
        let (_, rest) = p.split_once(':')?;
        let (ty, default) = match rest.split_once('=') {
            Some((t, _)) => (t.trim(), "="),
            None => (rest.trim(), ""),
        };
        shown.push(format!("{stars}{ty}{default}"));
    }
    (!shown.is_empty() && !result.is_empty()).then(|| format!("({}) -> {result}", shown.join(", ")))
}

fn segments(dir: &str) -> impl Iterator<Item = &str> {
    dir.split('/').filter(|s| !s.is_empty())
}

/// The file's directory with a trailing slash ("" at the root).
fn dir_of(file: &str) -> &str {
    file.rfind('/').map_or("", |i| &file[..=i])
}

/// The string literals of a top-level __all__ (assigned, then extended with +=); Some(None) when one is not a literal
/// list or tuple of strings, None when the module has no __all__.
fn python_all(root: Node) -> Option<Option<Vec<String>>> {
    let mut out: Option<Option<Vec<String>>> = None;
    for s in root.named_children() {
        if s.kind() != "expression_statement" {
            continue;
        }
        for a in s.named_children() {
            if !matches!(a.kind(), "assignment" | "augmented_assignment")
                || a.field("left").map(|l| l.text()).as_deref() != Some("__all__")
            {
                continue;
            }
            let names = a
                .field("right")
                .filter(|r| matches!(r.kind(), "list" | "tuple"))
                .and_then(|r| {
                    r.named_children()
                        .iter()
                        .map(|e| {
                            let parts = e.named_children();
                            (e.kind() == "string"
                                && parts.iter().all(|p| p.kind() != "interpolation"))
                            .then(|| {
                                parts
                                    .iter()
                                    .filter(|p| p.kind() == "string_content")
                                    .map(|p| p.text())
                                    .collect::<String>()
                            })
                        })
                        .collect::<Option<Vec<String>>>()
                });
            out = Some(match (a.kind(), out.take(), names) {
                (_, _, None) | (_, Some(None), _) => None,
                ("augmented_assignment", Some(Some(mut v)), Some(n)) => {
                    v.extend(n);
                    Some(v)
                }
                (_, _, Some(n)) => Some(n),
            });
        }
    }
    out
}

/// The names a Python module binds outside its top-level defs, classes and from-imports: by assignment, import, for,
/// with, except, del, a pattern, a def or import under a condition, or global in a function. With imports, also those
/// from-imports.
fn python_rebinds(root: Node, imports: bool) -> BTreeSet<String> {
    fn names(n: Node, out: &mut BTreeSet<String>) {
        match n.kind() {
            "identifier" => {
                out.insert(n.text());
            }
            // x.f = v and x[k] = v bind no name
            "attribute" | "subscript" => {}
            _ => n.named_children().into_iter().for_each(|c| names(c, out)),
        }
    }
    fn walk(n: Node, top: bool, inner: bool, imports: bool, out: &mut BTreeSet<String>) {
        let field = |f: &str, out: &mut BTreeSet<String>| {
            if let Some(x) = n.field(f) {
                names(x, out);
            }
        };
        match n.kind() {
            "global_statement" => names(n, out),
            "function_definition" | "class_definition" => {
                if !top && !inner {
                    field("name", out);
                }
                for c in n.named_children() {
                    walk(c, false, true, imports, out);
                }
                return;
            }
            "decorated_definition" => {
                for c in n.named_children() {
                    walk(c, top, inner, imports, out);
                }
                return;
            }
            _ if inner => {}
            "assignment" | "augmented_assignment" | "for_statement" => field("left", out),
            "named_expression" => field("name", out),
            "as_pattern" | "except_clause" => field("alias", out),
            "delete_statement" | "case_pattern" => names(n, out),
            "import_statement" | "import_from_statement"
                if n.kind() == "import_statement" || !top || imports =>
            {
                for i in n.fields("name") {
                    let local = match i.kind() {
                        "aliased_import" => i.field("alias"),
                        _ => i.named_children().into_iter().next(),
                    };
                    if let Some(l) = local {
                        out.insert(l.text());
                    }
                }
            }
            _ => {}
        }
        for c in n.named_children() {
            walk(c, false, inner, imports, out);
        }
    }
    let mut out = BTreeSet::new();
    for c in root.named_children() {
        walk(c, true, false, imports, &mut out);
    }
    out
}

/// Whether a module's function is bound again in the module that defines it, so that importing its name may give
/// something else.
fn rebound_at_home(
    cx: &mut Cx,
    id: &str,
    kept: &mut HashMap<String, BTreeSet<String>>,
) -> crate::error::Result<bool> {
    let Some((file, name)) = id.split_once('#') else {
        return Ok(false);
    };
    if !kept.contains_key(file) {
        let names = match cx.text(file, "exports are")? {
            Some(text) => tree::parse("python", &text)
                .map(|t| python_rebinds(t.root(), true))
                .unwrap_or_default(),
            None => return Ok(true),
        };
        kept.insert(file.to_string(), names);
    }
    Ok(kept[file].contains(name))
}

/// Groups exports by contract under one package label and counts what is not grouped.
fn group(
    cx: &mut Cx,
    label: &str,
    ids: BTreeSet<String>,
    contract: fn(&str) -> Option<String>,
    foreign: usize,
    groups: &mut BTreeMap<String, BTreeSet<String>>,
) -> crate::error::Result<()> {
    let mut by_contract: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut bare = 0;
    for id in ids {
        match cx.function(&id)?.and_then(contract) {
            Some(shape) => {
                by_contract.entry(shape).or_default().insert(id);
            }
            None => bare += 1,
        }
    }
    let lone = by_contract.values().filter(|ids| ids.len() < 2).count();
    for (n, why) in [
        (
            foreign,
            "re-exported from another package or module: not grouped",
        ),
        (
            bare,
            "take no parameters or have no typed signature: no contract to share",
        ),
        (
            lone,
            "share their contract with no other export: no peer group",
        ),
    ] {
        if n > 0 {
            cx.omissions
                .push(format!("exports of package {label}: {n} function(s) {why}"));
        }
    }
    for (shape, ids) in by_contract.into_iter().filter(|(_, ids)| ids.len() >= 2) {
        groups
            .entry(format!("exports of package {label}, contract {shape}"))
            .or_default()
            .extend(ids);
    }
    Ok(())
}

/// The refs a file's module makes, by where their name starts: (line, column) to targets.
fn refs_at(cx: &Cx, file: &str) -> crate::error::Result<HashMap<(i64, i64), BTreeSet<String>>> {
    let mut at: HashMap<(i64, i64), BTreeSet<String>> = HashMap::new();
    for r in cx.store.refs_from(&skim_core::model::symbol_id(
        file,
        skim_core::model::MODULE_NAME,
    ))? {
        at.entry((r.range.start_line, r.range.start_col))
            .or_default()
            .insert(r.to_id);
    }
    Ok(at)
}

/// The one function a name at a point refers to.
fn one_function(
    cx: &mut Cx,
    at: &HashMap<(i64, i64), BTreeSet<String>>,
    n: Node,
) -> crate::error::Result<Option<String>> {
    let p = n.start_pos();
    let Some(targets) = at.get(&(p.row as i64 + 1, p.column as i64 + 1)) else {
        return Ok(None);
    };
    let mut functions = Vec::new();
    for t in targets {
        if cx.function(t)?.is_some() {
            functions.push(t.clone());
        }
    }
    Ok((functions.len() == 1).then(|| functions.remove(0)))
}

/// Which of a Go package's vars have a use outside tests that is no proven read: called, passed, returned, compared, put
/// in a literal or on the right of an assignment. What is left (assigned, its address taken, a range or receive target)
/// may give it another function. A local of the same name counts too, and so does a file that cannot be read.
fn go_vars_written(
    cx: &mut Cx,
    languages: &HashMap<String, String>,
    dir: &str,
    path: &str,
    names: &BTreeSet<String>,
) -> BTreeSet<String> {
    let proven = |use_: Node| {
        let mut x = use_;
        while let Some(p) = x
            .parent()
            .filter(|p| p.kind() == "parenthesized_expression")
        {
            x = p;
        }
        x.parent().is_some_and(|p| match p.kind() {
            "call_expression" => p.field("function") == Some(x),
            "argument_list" | "literal_element" | "binary_expression" => true,
            "var_spec" => p.fields("name").contains(&x),
            "expression_list" => p.parent().is_some_and(|q| {
                q.kind() == "return_statement"
                    || q.field("right") == Some(p)
                    || q.field("value") == Some(p)
            }),
            _ => false,
        })
    };
    let mut out = BTreeSet::new();
    for file in languages
        .iter()
        .filter(|(f, l)| *l == "go" && (cx.inputs.is_test)(f).is_none())
        .map(|(f, _)| f)
    {
        let own = dir_of(file) == dir;
        let Some(text) = (cx.inputs.read)(file) else {
            if own {
                out.extend(names.iter().cloned());
            }
            continue;
        };
        let may_import = text.contains(path) || skim_core::re!(r"\\[xuU0-7]").test(&text);
        if !(own || may_import) || !names.iter().any(|n| text.contains(n.as_str())) {
            continue;
        }
        let Ok(t) = tree::parse("go", &text) else {
            out.extend(names.iter().cloned());
            continue;
        };
        let root = t.root();
        // the names the file gives the package, one per import; . makes the package's names the file's own. Without an
        // alias it is the package clause's, which may differ from the path: then any x.Name counts
        let aliases: Vec<Option<String>> = super::super::go_types::imports(root)
            .into_iter()
            .filter(|i| i.path.as_deref().is_none_or(|p| p == path))
            .map(|i| i.alias)
            .collect();
        if own || aliases.iter().flatten().any(|a| a == ".") {
            for i in root.descendants_of_type(&["identifier"]) {
                let n = i.text();
                if names.contains(&n) && !proven(i) {
                    out.insert(n);
                }
            }
        }
        for s in root.descendants_of_type(&["selector_expression"]) {
            let (Some(o), Some(f)) = (s.field("operand"), s.field("field")) else {
                continue;
            };
            let ours = o.kind() == "identifier"
                && aliases
                    .iter()
                    .any(|a| a.as_ref().is_none_or(|a| *a == o.text()));
            if ours && names.contains(&f.text()) && !proven(s) {
                out.insert(f.text());
            }
        }
    }
    out
}

pub(super) fn go(
    cx: &mut Cx,
    languages: &HashMap<String, String>,
    groups: &mut BTreeMap<String, BTreeSet<String>>,
) -> crate::error::Result<()> {
    let mut dirs: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (f, l) in languages {
        if l == "go"
            && !f.ends_with("_test.go")
            && !segments(dir_of(f)).any(|s| matches!(s, "internal" | "vendor" | "testdata"))
        {
            dirs.entry(dir_of(f)).or_default().push(f);
        }
    }
    // the module (root, path) and the import path of each package
    let mut modules: HashMap<&str, Option<(String, String)>> = HashMap::new();
    let mut paths: HashMap<String, String> = HashMap::new();
    for &dir in dirs.keys() {
        // the nearest go.mod above names the module the package's import path starts with
        let mut module = None;
        let mut at = dir;
        loop {
            if let Some(text) = (cx.inputs.read)(&format!("{at}go.mod")) {
                module = skim_core::re!(r"^module\s+(\S+)", "m")
                    .exec(&text)
                    .map(|m| (at.to_string(), m.get(1).unwrap_or_default().to_string()));
                break;
            }
            if at.is_empty() {
                break;
            }
            at = dir_of(&at[..at.len() - 1]);
        }
        let label = match &module {
            Some((root, path)) if dir.len() > root.len() => {
                format!("{path}/{}", dir[root.len()..].trim_end_matches('/'))
            }
            Some((_, path)) => path.clone(),
            None => dir.trim_end_matches('/').to_string(),
        };
        modules.insert(dir, module);
        paths.insert(dir.to_string(), label);
    }
    let labels = super::labels(paths.clone().into_iter());
    'packages: for (dir, mut files) in dirs {
        files.retain(|f| (cx.inputs.scope)(f));
        files.sort();
        let (module, label) = (&modules[dir], &labels[dir]);
        let (mut ids, mut foreign) = (BTreeSet::new(), 0);
        let mut aliases: Vec<(String, String)> = Vec::new();
        let mut held = 0;
        for file in files {
            let Some(text) = cx.text(file, "exports are")? else {
                continue;
            };
            if skim_core::re!(r"^package\s+main\b", "m").test(&text) {
                continue 'packages;
            }
            for s in cx.store.list_symbols(Some(file))? {
                if s.exported && s.kind == "function" && cx.function(&s.id)?.is_some() {
                    ids.insert(s.id);
                }
            }
            if !text.contains("var") {
                continue;
            }
            let Ok(t) = tree::parse("go", &text) else {
                continue;
            };
            let at = refs_at(cx, file)?;
            for decl in t
                .root()
                .named_children()
                .into_iter()
                .filter(|d| d.kind() == "var_declaration")
            {
                let specs: Vec<Node> = decl
                    .named_children()
                    .into_iter()
                    .flat_map(|c| {
                        if c.kind() == "var_spec_list" {
                            c.named_children()
                        } else {
                            vec![c]
                        }
                    })
                    .filter(|c| c.kind() == "var_spec")
                    .collect();
                for spec in specs {
                    let names = spec.fields("name");
                    let values = spec
                        .field("value")
                        .map(|v| v.named_children())
                        .unwrap_or_default();
                    if names.len() != values.len() {
                        continue;
                    }
                    let func_type = spec
                        .field("type")
                        .is_none_or(|t| t.kind() == "function_type");
                    for (name, value) in names.iter().zip(&values) {
                        if !name.text().starts_with(char::is_uppercase) {
                            continue;
                        }
                        let mut v = *value;
                        while let Some(inner) = (v.kind() == "parenthesized_expression")
                            .then(|| v.named_children().first().copied())
                            .flatten()
                        {
                            v = inner;
                        }
                        // an instance of a generic function has another signature than the function
                        let instance = matches!(
                            v.kind(),
                            "index_expression" | "type_instantiation_expression"
                        );
                        if instance {
                            v = v.field("operand").or(v.field("type")).unwrap_or(v);
                        }
                        let named = match v.kind() {
                            "func_literal" => {
                                held += 1;
                                continue;
                            }
                            "selector_expression" => v.field("field"),
                            "identifier" => Some(v),
                            _ => None,
                        };
                        let Some(named) = named else { continue };
                        let Some(target) = one_function(cx, &at, named)? else {
                            continue;
                        };
                        if instance || !func_type {
                            held += 1;
                            continue;
                        }
                        aliases.push((skim_core::model::symbol_id(file, &name.text()), target));
                    }
                }
            }
        }
        if held > 0 {
            cx.omissions.push(format!(
                "exports of package {label}: {held} exported var(s) hold a function literal, an instance of a generic function or a function under a named type: not grouped"
            ));
        }
        // a var may be given another function later
        let names = aliases
            .iter()
            .filter_map(|(id, _)| Some(id.split_once('#')?.1.to_string()))
            .collect::<BTreeSet<_>>();
        let written = if names.is_empty() {
            BTreeSet::new()
        } else {
            go_vars_written(cx, languages, dir, &paths[dir], &names)
        };
        for (var, target) in aliases {
            if var
                .split_once('#')
                .is_some_and(|(_, n)| written.contains(n))
            {
                cx.reassigned.insert(var);
                continue;
            }
            let same_module = module
                .as_ref()
                .is_none_or(|(root, _)| target.starts_with(root.as_str()));
            if same_module {
                ids.insert(target);
            } else {
                foreign += 1;
            }
        }
        if !ids.is_empty() {
            group(cx, label, ids, go_contract, foreign, groups)?;
        }
    }
    Ok(())
}

pub(super) fn python(
    cx: &mut Cx,
    languages: &HashMap<String, String>,
    groups: &mut BTreeMap<String, BTreeSet<String>>,
) -> crate::error::Result<()> {
    let inits: BTreeSet<&str> = languages
        .iter()
        .filter(|(f, l)| {
            *l == "python" && (f.as_str() == "__init__.py" || f.ends_with("/__init__.py"))
        })
        .map(|(f, _)| f.as_str())
        .collect();
    let mut names: Vec<(String, String)> = Vec::new();
    for &init in &inits {
        let dir = dir_of(init);
        // the dotted name: up through the directories that are packages too
        let mut name: Vec<&str> = Vec::new();
        let mut at = dir;
        while !at.is_empty() && inits.contains(format!("{at}__init__.py").as_str()) {
            let d = &at[..at.len() - 1];
            name.push(d.rsplit('/').next().unwrap_or(d));
            at = dir_of(d);
        }
        name.reverse();
        let label = if name.is_empty() {
            dir.trim_end_matches('/').to_string()
        } else {
            name.join(".")
        };
        names.push((dir.to_string(), label));
    }
    let labels = super::labels(names.into_iter());
    let mut homes: HashMap<String, BTreeSet<String>> = HashMap::new();
    for &init in &inits {
        let dir = dir_of(init);
        if !(cx.inputs.scope)(init) || segments(dir).any(|s| s.starts_with('_')) {
            continue;
        }
        let label = &labels[dir];
        let Some(text) = cx.text(init, "exports are")? else {
            continue;
        };
        let Ok(t) = tree::parse("python", &text) else {
            continue;
        };
        let root = t.root();
        let all = python_all(root);
        if all == Some(None) {
            cx.omissions.push(format!(
                "exports of package {label} ({init}): __all__ is not a literal list of names: exports not read"
            ));
            continue;
        }
        let at = refs_at(cx, init)?;
        let module = skim_core::model::symbol_id(init, skim_core::model::MODULE_NAME);
        let imports = cx.store.edges_from(&module, Some(&["imports"]))?;
        // each public name the module binds, to the function it is (None: bound to something else)
        let mut bound: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
        let mut star_dynamic = 0;
        for s in root.named_children() {
            let def = if s.kind() == "decorated_definition" {
                s.field("definition")
            } else {
                Some(s)
            };
            match def.map(|d| d.kind()) {
                Some("function_definition" | "class_definition") => {
                    let d = def.expect("matched");
                    if let Some(n) = d.field("name") {
                        let id = skim_core::model::symbol_id(init, &n.text());
                        let f = (d.kind() == "function_definition" && cx.function(&id)?.is_some())
                            .then_some(id);
                        bound.entry(n.text()).or_default().push(f);
                    }
                }
                _ if s.kind() == "import_from_statement" => {
                    if s.named_children()
                        .iter()
                        .any(|c| c.kind() == "wildcard_import")
                    {
                        let line = s.start_pos().row as i64 + 1;
                        let targets: BTreeSet<&str> = imports
                            .iter()
                            .filter(|e| e.provenance.start_line == line)
                            .filter_map(|e| e.to_id.strip_suffix("#<module>"))
                            .filter(|f| languages.get(*f).is_some_and(|l| l == "python"))
                            .collect();
                        for f in targets {
                            let Some(src) = cx.text(f, "exports are")? else {
                                continue;
                            };
                            let listed = tree::parse("python", &src)
                                .ok()
                                .and_then(|t| python_all(t.root()));
                            if listed == Some(None) {
                                star_dynamic += 1;
                                continue;
                            }
                            for sym in cx.store.list_symbols(Some(f))? {
                                let top = !sym.id[f.len() + 1..].contains('.');
                                let public = match &listed {
                                    Some(Some(names)) => names.contains(&sym.name),
                                    _ => !sym.name.starts_with('_'),
                                };
                                if top && public && FUNCTION_KINDS.contains(&sym.kind.as_str()) {
                                    let again = cx.function(&sym.id)?.is_none()
                                        || rebound_at_home(cx, &sym.id, &mut homes)?;
                                    let binds = bound.entry(sym.name.clone()).or_default();
                                    binds.push(Some(sym.id));
                                    if again {
                                        binds.push(None);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    for n in s.fields("name") {
                        let (local, named) = match n.kind() {
                            "aliased_import" => (n.field("alias"), n.field("name")),
                            _ => (Some(n), Some(n)),
                        };
                        let (Some(local), Some(named)) = (local, named) else {
                            continue;
                        };
                        let f = one_function(cx, &at, named)?;
                        let again = match &f {
                            Some(id) => rebound_at_home(cx, id, &mut homes)?,
                            None => false,
                        };
                        let binds = bound.entry(local.text()).or_default();
                        binds.push(f);
                        if again {
                            binds.push(None);
                        }
                    }
                }
                _ => {}
            }
        }
        for name in python_rebinds(root, false) {
            bound.entry(name).or_default().push(None);
        }
        let mut ids = BTreeSet::new();
        let (mut foreign, mut conflicting) = (0, 0);
        for (local, targets) in bound {
            let public = match &all {
                Some(Some(names)) => names.contains(&local),
                _ => !local.starts_with('_'),
            };
            if !public {
                continue;
            }
            let distinct: BTreeSet<&Option<String>> = targets.iter().collect();
            match distinct.into_iter().collect::<Vec<_>>().as_slice() {
                [Some(id)] if id.starts_with(dir) => {
                    ids.insert(id.clone());
                }
                [Some(_)] => foreign += 1,
                [None] => {}
                _ => conflicting += 1,
            }
        }
        if conflicting + star_dynamic > 0 {
            cx.omissions.push(format!(
                "exports of package {label}: {conflicting} name(s) bound more than once and {star_dynamic} star import(s) of a module with a non-literal __all__: not read"
            ));
        }
        if !ids.is_empty() {
            group(cx, label, ids, python_contract, foreign, groups)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{go_contract, python_contract};

    #[test]
    fn go_and_python_contracts_keep_types_and_results_and_drop_names() {
        assert_eq!(
            go_contract(
                "func Build(ctx context.Context, name string, opts ...Option) (*Result, error)"
            )
            .as_deref(),
            Some("func(context.Context, string, ...Option) (*Result, error)")
        );
        assert_eq!(
            go_contract("func Run(a, b string) error").as_deref(),
            Some("func(string, string) error")
        );
        assert_eq!(go_contract("func Stop()"), None);
        assert_eq!(
            python_contract("def build(name: str, force: bool = False, *rest: str) -> int")
                .as_deref(),
            Some("(str, bool=, *str) -> int")
        );
        assert_eq!(
            python_contract("async def go(a: dict[str, int], *, b: int) -> None").as_deref(),
            Some("(dict[str, int], *, int) -> None")
        );
        assert_eq!(python_contract("def test(name, force=False)"), None);
        assert_eq!(python_contract("def f(a: int)"), None);
    }
}
