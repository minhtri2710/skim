//! knip-style dead code rules (src/rules/unused.ts): unused:file, unused:export, unused:dependency, unused:class-member
//! and unused:enum-member, from the index's references, import edges and the files' manifests and tool configs.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};

use super::config_ast::{ConfigFacts, build_facts, config_facts, is_config_file, parse_jsonc};
use super::embed::embedded_files;
use super::imports::{ImportEdge, import_edges};
use super::lockfile;
use super::monorepo::{
    convention_facts, framework_entries, is_convention_file, is_workflow, manifest_globs,
    pnpm_globs, workspace_dirs,
};
use crate::config::RulesConfig;
use crate::lang::catalog::LIFECYCLE_MEMBERS;
use crate::nav::files::{read_text, workspace_files};
use crate::npath;
use crate::slice::target::display_target;
use crate::store::{Store, Use};
use crate::workspace::Workspace;
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{
    EntryPointFact, FileFact, FindingFact, Location, MODULE_NAME, SymbolFact, finding_id,
};

const DEFAULT_ENTRY_PATTERNS: &[&str] = &[
    r"(^|/)(index|main|cli|server|app)\.[cm]?[jt]sx?$",
    r"\.d\.[cm]?ts$",
    r"(^|/)[^/]+\.(config|setup)\.[cm]?[jt]s$",
    r"(^|/)\.(eslintrc|babelrc|prettierrc|stylelintrc|lintstagedrc|mocharc)\.[cm]?js$",
    r"(^|/)app/(.+/)?(page|layout|template|route|loading|error|global-error|not-found|default|head|icon|apple-icon|opengraph-image|twitter-image|sitemap|robots|manifest)\.[cm]?[jt]sx?$",
    r"(^|/)pages/.+\.[cm]?[jt]sx?$",
    r"(^|/)(src/)?(middleware|instrumentation)\.[cm]?[jt]s$",
    r"\.stories\.[cm]?[jt]sx?$",
    r"(^|/)\.storybook/[^/]+\.[cm]?[jt]sx?$",
    r"(^|/)prisma/seed\.[cm]?[jt]s$",
    r"(^|/)(migrations|seeders|seeds)/.+\.([cm]?[jt]s|py)$",
    r"(^|/)(__main__|__init__|main|app|cli|server|manage|wsgi|asgi|setup|conftest)\.py$",
    r"(^|/)alembic/(env|versions/[^/]+)\.py$",
];
const DEPENDENCY_FIELDS: &[&str] = &["dependencies", "devDependencies", "optionalDependencies"];
const UNUSED_CAVEAT: &str = "static imports and references only: files loaded by computed paths, reflection or framework conventions skim does not know are not seen";
const EXPORT_KINDS: &[&str] = &[
    "function",
    "arrow",
    "class",
    "interface",
    "type",
    "enum",
    "variable",
];
const SYNTAX_EXPORT_KINDS: &[&str] = &["function", "class"];
const SYNTAX_EXPORT_CAVEAT: &str = "references the scope resolver binds, and no mention of the name in another package's (Go) or file's (Python) code: uses by reflection or computed names are not seen";
const MEMBER_LANGUAGES: &[&str] = &[
    "typescript",
    "javascript",
    "python",
    "java",
    "csharp",
    "kotlin",
];
const MEMBER_KINDS: &[&str] = &["method", "arrow", "field"];
const MEMBER_CAVEAT: &str = "references the checker or the scope resolver binds: members reached by reflection, templates or serialization are not seen";

fn se(e: impl ToString) -> String {
    e.to_string()
}

fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

fn provenance(source: &str, confidence: f64, detail: impl Into<String>) -> Value {
    obj(vec![
        ("source", Value::str(source)),
        ("confidence", Value::Number(confidence)),
        ("detail", Value::str(detail.into())),
    ])
}

fn is_ts_family(language: &str) -> bool {
    language == "typescript" || language == "javascript"
}

fn is_declaration(file: &str) -> bool {
    skim_core::re!(r"\.d\.[cm]?ts$").test(file)
}

fn read_json(path: &str) -> Option<Object> {
    let text = std::fs::read_to_string(path).ok()?;
    match js::parse_json(&text) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

/// compilerOptions of a tsconfig.json, which may hold comments and trailing commas.
fn tsconfig_options(path: &str) -> Object {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Object::new();
    };
    match parse_jsonc(path, &text) {
        Some(Value::Object(root)) => match root.get("compilerOptions") {
            Some(Value::Object(o)) => o.clone(),
            _ => Object::new(),
        },
        _ => Object::new(),
    }
}

/// Package name of a bare import specifier: "@scope/name/sub" -> "@scope/name", "name/sub" -> "name".
fn package_name(spec: &str) -> String {
    spec.split('/')
        .take(if spec.starts_with('@') { 2 } else { 1 })
        .collect::<Vec<_>>()
        .join("/")
}

fn strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Object(o)) => o.iter().flat_map(|(_, x)| strings(Some(x))).collect(),
        Some(Value::Array(a)) => a.iter().flat_map(|x| strings(Some(x))).collect(),
        _ => Vec::new(),
    }
}

fn keys_of(json: &Object, field: &str) -> Vec<String> {
    match json.get(field) {
        Some(Value::Object(o)) => o.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    }
}

struct Manifest {
    /// Logical path of the package.json and its directory prefix ("" or "dir/").
    path: String,
    dir: String,
    json: Object,
    text: String,
}

fn manifests(ws: &Workspace, files: &[String]) -> Vec<Manifest> {
    files
        .iter()
        .filter(|f| *f == "package.json" || f.ends_with("/package.json"))
        .filter_map(|path| {
            let text = read_text(ws, path)?;
            match js::parse_json(&text) {
                Ok(Value::Object(json)) => Some(Manifest {
                    path: path.clone(),
                    dir: path[..path.len() - "package.json".len()].to_string(),
                    json,
                    text,
                }),
                _ => None,
            }
        })
        .collect()
}

/// The packages of the workspace: the directories the globs of the root package.json workspaces and the
/// pnpm-workspace.yaml select (every manifest's directory when no glob is declared).
struct WorkspacePackages<'a> {
    pkgs: &'a [Manifest],
    internal: HashSet<String>,
}

fn workspace_packages<'a>(
    ws: &Workspace,
    files: &[String],
    pkgs: &'a [Manifest],
) -> WorkspacePackages<'a> {
    let dirs: Vec<&str> = pkgs.iter().map(|m| m.dir.as_str()).collect();
    let mut declared = false;
    let mut internal: HashSet<String> = HashSet::new();
    let mut select = |dir: &str, globs: Vec<String>| {
        if globs.is_empty() {
            return;
        }
        declared = true;
        internal.insert(dir.to_string());
        internal.extend(workspace_dirs(dir, &globs, &dirs));
    };
    for m in pkgs {
        select(&m.dir, manifest_globs(&m.json));
    }
    for path in files
        .iter()
        .filter(|f| *f == "pnpm-workspace.yaml" || f.ends_with("/pnpm-workspace.yaml"))
    {
        let dir = &path[..path.len() - "pnpm-workspace.yaml".len()];
        select(dir, pnpm_globs(&read_text(ws, path).unwrap_or_default()));
    }
    if !declared {
        internal = dirs.iter().map(|d| d.to_string()).collect();
    }
    WorkspacePackages { pkgs, internal }
}

impl WorkspacePackages<'_> {
    fn owner(&self, file: &str) -> Option<&Manifest> {
        self.pkgs
            .iter()
            .filter(|p| file.starts_with(&p.dir))
            .max_by_key(|p| p.dir.len())
    }

    fn by_name(&self, name: &str) -> Option<&Manifest> {
        self.pkgs.iter().find(|p| {
            self.internal.contains(&p.dir)
                && p.json.get("name").and_then(Value::as_str) == Some(name)
        })
    }

    /// (importing package directory, imported workspace package name) of the imports that cross packages.
    fn cross_imports(&self, edges: &[ImportEdge]) -> BTreeSet<(String, String)> {
        let mut out = BTreeSet::new();
        for e in edges {
            let Some(to) = e.to_file.as_deref() else {
                continue;
            };
            let (Some(from), Some(target)) = (self.owner(&e.from), self.owner(to)) else {
                continue;
            };
            if from.dir == target.dir || !self.internal.contains(&target.dir) {
                continue;
            }
            if let Some(name) = target.json.get("name").and_then(Value::as_str) {
                out.insert((from.dir.clone(), name.to_string()));
            }
        }
        out
    }
}

/// A path named by a manifest, as an existing workspace file: as written, or its source under src/ for a build output.
pub(crate) fn source_of(dir: &str, rel: &str, known: &HashSet<String>) -> Option<String> {
    let clean = skim_core::re!(r"^\.\/").replace_first(rel, "");
    let direct = format!("{dir}{clean}");
    if known.contains(&direct) {
        return Some(direct);
    }
    let stem = skim_core::re!(r"^(dist|build|lib|out)\/").replace_first(&clean, "src/");
    let stem = skim_core::re!(r"\.(d\.)?[cm]?[jt]sx?$").replace_first(&stem, "");
    for ext in [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"] {
        let c = format!("{dir}{stem}{ext}");
        if known.contains(&c) {
            return Some(c);
        }
    }
    let trimmed = skim_core::re!(r"\/$").replace_first(&clean, "");
    for ext in ["/index.ts", "/index.js"] {
        let c = format!("{dir}{trimmed}{ext}");
        if known.contains(&c) {
            return Some(c);
        }
    }
    None
}

/// Words of package.json scripts, split at whitespace and shell operators.
fn script_words(json: &Object) -> Vec<String> {
    let re = skim_core::re!(r#"[\s;&|()<>="'`]+"#);
    strings(json.get("scripts"))
        .iter()
        .flat_map(|s| re.split(s))
        .flatten()
        .filter(|w| !w.is_empty())
        .collect()
}

fn manifest_entries(m: &Manifest, known: &HashSet<String>) -> Vec<String> {
    let mut named = Vec::new();
    for k in ["main", "module", "exports", "bin", "browser"] {
        named.extend(strings(m.json.get(k)));
    }
    named.extend(script_words(&m.json));
    named
        .iter()
        .filter_map(|p| source_of(&m.dir, p, known))
        .collect()
}

/// Files package manifests name as what runs or is loaded without a bundler: main, module, exports, bin, browser and
/// the files their scripts name.
pub(super) fn runtime_roots(
    ws: &Workspace,
    all: &[String],
    known: &HashSet<String>,
) -> HashSet<String> {
    manifests(ws, all)
        .iter()
        .flat_map(|m| manifest_entries(m, known))
        .collect()
}

/// Files named by "pkg.module:function" console scripts in pyproject.toml files.
fn pyproject_entries(ws: &Workspace, files: &[String], known: &HashSet<String>) -> Vec<String> {
    let re = skim_core::re!(r#"=\s*["']([A-Za-z_][\w.]*):[\w.]+["']"#);
    let mut out = Vec::new();
    for path in files
        .iter()
        .filter(|f| *f == "pyproject.toml" || f.ends_with("/pyproject.toml"))
    {
        let dir = &path[..path.len() - "pyproject.toml".len()];
        let text = read_text(ws, path).unwrap_or_default();
        let mut at = 0;
        while let Some(m) = re.exec_at(&text, at) {
            let module = m.get(1).unwrap_or_default().replace('.', "/");
            let hit = [
                format!("{dir}{module}.py"),
                format!("{dir}{module}/__init__.py"),
                format!("{dir}src/{module}.py"),
                format!("{dir}src/{module}/__init__.py"),
            ]
            .into_iter()
            .find(|f| known.contains(f));
            if let Some(h) = hit {
                out.push(h);
            }
            at = m.end().max(at + 1);
        }
    }
    out
}

/// 1-based line of the first occurrence of a quoted key in a text; 1 when absent.
fn line_of_key(text: &str, key: &str) -> i64 {
    match text.find(&Value::str(key).to_json()) {
        None => 1,
        Some(at) => text[..at].matches('\n').count() as i64 + 1,
    }
}

/// "a/b.ts#Foo.bar" -> "a/b.ts#Foo"; None for a top-level symbol.
fn parent_id(s: &SymbolFact) -> Option<String> {
    let qualified = &s.id[s.file.len() + 1..];
    let dot = qualified.rfind('.')?;
    Some(format!("{}#{}", s.file, &qualified[..dot]))
}

/// Classes and enums whose members some code reads by a computed name (this[key], getattr(self, name), Object.values(E)), sorted.
pub fn dynamic_member_targets(store: &Store) -> Result<Vec<String>, String> {
    let mut v = store.dynamic_member_targets().map_err(se)?;
    js::sort_strings(&mut v);
    Ok(v)
}

/// The index tables the unused rules read, each read once per run.
struct Facts {
    languages: HashMap<String, String>,
    symbols: std::sync::Arc<Vec<SymbolFact>>,
    uses: Vec<Use>,
    dynamic: HashSet<String>,
    entry_points: Vec<EntryPointFact>,
}

/// Files a package.json exposes to other packages: main, module, types, exports and browser (not bin or scripts).
/// A "private": true package is never published, so it has none.
fn public_entries(m: &Manifest, known: &HashSet<String>) -> Vec<String> {
    if m.json.get("private") == Some(&Value::Bool(true)) {
        return Vec::new();
    }
    let mut named = Vec::new();
    for k in ["main", "module", "types", "exports", "browser"] {
        named.extend(strings(m.json.get(k)));
    }
    named
        .iter()
        .filter_map(|p| source_of(&m.dir, p, known))
        .collect()
}

struct MemberContext<'a> {
    ws: &'a Workspace,
    facts: &'a Facts,
    class_rule: Option<String>,
    enum_rule: Option<String>,
    pkgs: &'a [Manifest],
    known: &'a HashSet<String>,
    unreachable: &'a HashSet<String>,
}

struct Candidate<'a> {
    member: &'a SymbolFact,
    container: &'a SymbolFact,
    language: String,
}

fn family(l: Option<&str>) -> Option<String> {
    l.map(|x| {
        if x == "java" || x == "kotlin" {
            "jvm".to_string()
        } else {
            x.to_string()
        }
    })
}

/// Identifier-like words of a text with their start order, as the reference's /[A-Za-z_$][\w$]*/g.
fn words(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    while i < b.len() {
        if b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] == b'$' {
            let s = i;
            while i < b.len() && word(b[i]) {
                i += 1;
            }
            out.push(&text[s..i]);
        } else {
            i += 1;
        }
    }
    out
}

fn dir_of(file: &str) -> String {
    file.rfind('/')
        .map_or(String::new(), |i| file[..i].to_string())
}

/// unused:class-member and unused:enum-member: a member is unused when no reference fact or edge points to it from
/// outside its own body. Exempt: overrides and implementations, decorated members and the public members of decorated
/// classes, lifecycle and protocol names, Python dunders, constructors, public members of exported classes a package.json
/// exposes, and every member of a class or enum read by a computed name. Java, C#, Kotlin and Python: only non-public
/// members, and only when the name occurs nowhere else in a file of the language.
fn member_findings(ctx: &MemberContext) -> Vec<FindingFact> {
    let facts = ctx.facts;
    if ctx.class_rule.is_none() && ctx.enum_rule.is_none() {
        return Vec::new();
    }
    let by_id: HashMap<&str, &SymbolFact> =
        facts.symbols.iter().map(|s| (s.id.as_str(), s)).collect();
    let inside = |from: &str, id: &str| from == id || from.starts_with(&format!("{id}."));
    let mut used: HashSet<&str> = HashSet::new();
    let mut overriding: HashSet<&str> = HashSet::new();
    for u in &facts.uses {
        if u.source == "edge" && u.kind == "overrides" {
            overriding.insert(&u.from_id);
            overriding.insert(&u.to_id);
        } else if !inside(&u.from_id, &u.to_id) {
            used.insert(&u.to_id);
        }
    }
    for ep in &facts.entry_points {
        used.insert(&ep.symbol_id);
    }
    let public_files: HashSet<String> = ctx
        .pkgs
        .iter()
        .flat_map(|m| public_entries(m, ctx.known))
        .collect();
    let mut public_api: HashSet<&str> = HashSet::new();
    for s in facts.symbols.iter() {
        if s.exported && public_files.contains(&s.file) {
            public_api.insert(&s.id);
        }
    }
    for u in &facts.uses {
        if u.source == "ref" && u.kind == "import" && public_files.contains(&u.file) {
            public_api.insert(&u.to_id);
        }
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for s in facts.symbols.iter() {
        if !MEMBER_KINDS.contains(&s.kind.as_str())
            || is_declaration(&s.file)
            || ctx.unreachable.contains(&s.file)
        {
            continue;
        }
        let Some(language) = facts.languages.get(&s.file) else {
            continue;
        };
        if !MEMBER_LANGUAGES.contains(&language.as_str()) {
            continue;
        }
        let Some(container) = parent_id(s).and_then(|p| by_id.get(p.as_str()).copied()) else {
            continue;
        };
        if container.kind != "class" && container.kind != "enum" {
            continue;
        }
        let enabled = if container.kind == "enum" {
            ctx.enum_rule.is_some()
        } else {
            ctx.class_rule.is_some()
        };
        if !enabled {
            continue;
        }
        if facts.dynamic.contains(&container.id)
            || overriding.contains(s.id.as_str())
            || !s.decorators.is_empty()
        {
            continue;
        }
        if LIFECYCLE_MEMBERS.contains(&s.name.as_str())
            || skim_core::re!(r"^__\w+__$").test(&s.name)
            || s.name == container.name
        {
            continue;
        }
        if !is_ts_family(language) && s.exported {
            continue;
        }
        if s.exported
            && (!container.decorators.is_empty() || public_api.contains(container.id.as_str()))
        {
            continue;
        }
        candidates.push(Candidate {
            member: s,
            container,
            language: language.clone(),
        });
    }

    // members sharing a name in one class (a getter and its setter, Java overloads) are used together
    let mut used_names: HashSet<String> = HashSet::new();
    for s in facts.symbols.iter() {
        if let Some(pid) = parent_id(s)
            && used.contains(s.id.as_str())
        {
            used_names.insert(format!("{pid}\0{}", s.name));
        }
    }
    let unused: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| {
            !used.contains(c.member.id.as_str())
                && !used_names.contains(&format!("{}\0{}", c.container.id, c.member.name))
        })
        .collect();

    let guarded: Vec<&Candidate> = unused
        .iter()
        .copied()
        .filter(|c| !is_ts_family(&c.language))
        .collect();
    let mentioned = mention_index(ctx, &guarded);
    let mut out = Vec::new();
    for c in unused {
        let typed = is_ts_family(&c.language);
        if !typed && mentioned(c) {
            continue;
        }
        let is_enum = c.container.kind == "enum";
        let rule_id = if is_enum {
            "unused:enum-member"
        } else {
            "unused:class-member"
        };
        let severity = if is_enum {
            ctx.enum_rule.clone()
        } else {
            ctx.class_rule.clone()
        }
        .expect("enabled rule");
        let what = if is_enum {
            "enum member"
        } else if c.member.kind == "field" {
            "property"
        } else {
            "method"
        };
        let loc = Location {
            file: c.member.file.clone(),
            start_line: c.member.range.start_line,
            end_line: c.member.range.start_line,
        };
        let detail = if typed {
            MEMBER_CAVEAT.to_string()
        } else {
            format!(
                "{MEMBER_CAVEAT}; the name occurs nowhere else in {} files",
                c.language
            )
        };
        out.push(FindingFact {
            id: finding_id(rule_id, &loc, std::slice::from_ref(&c.member.id)),
            rule_id: rule_id.into(),
            severity,
            message: format!(
                "{what} {} of {} {} is never used: remove it",
                c.member.name, c.container.kind, c.container.name
            ),
            location: loc,
            evidence: obj(vec![
                ("symbol", Value::str(display_target(&c.member.id))),
                ("container", Value::str(display_target(&c.container.id))),
                ("kind", Value::str(c.member.kind.clone())),
                (
                    "provenance",
                    provenance(
                        if typed { "type" } else { "scope" },
                        if typed { 0.9 } else { 0.75 },
                        detail,
                    ),
                ),
            ]),
        });
    }
    out
}

/// For the tree-sitter languages: whether a candidate's name occurs in a file of its language (Java and Kotlin together)
/// outside its own lines.
fn mention_index<'a>(
    ctx: &'a MemberContext,
    guarded: &[&Candidate],
) -> impl Fn(&Candidate) -> bool + 'a {
    let names: HashSet<&str> = guarded.iter().map(|c| c.member.name.as_str()).collect();
    let families: HashSet<Option<String>> =
        guarded.iter().map(|c| family(Some(&c.language))).collect();
    let mut seen: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    if !names.is_empty() {
        let files: Vec<&String> = ctx
            .facts
            .languages
            .iter()
            .filter(|(_, language)| families.contains(&family(Some(language))))
            .map(|(file, _)| file)
            .collect();
        // the files are read and scanned on several threads; hits are merged in file order
        let hits = crate::par::map(&files, |file| {
            let text = read_text(ctx.ws, file).unwrap_or_default();
            let mut found: Vec<(&str, i64)> = Vec::new();
            for (i, line) in text.split('\n').enumerate() {
                for w in words(line) {
                    if let Some(name) = names.get(w) {
                        found.push((name, i as i64 + 1));
                    }
                }
            }
            found
                .into_iter()
                .map(|(w, line)| (w.to_string(), line))
                .collect::<Vec<_>>()
        });
        for (file, found) in files.iter().zip(hits) {
            for (w, line) in found {
                seen.entry(w).or_default().push(((*file).clone(), line));
            }
        }
    }
    let languages = &ctx.facts.languages;
    move |c: &Candidate| {
        seen.get(&c.member.name).is_some_and(|list| {
            list.iter().any(|(file, line)| {
                family(languages.get(file).map(String::as_str)) == family(Some(&c.language))
                    && !(*file == c.member.file
                        && *line >= c.member.range.start_line
                        && *line <= c.member.range.end_line)
            })
        })
    }
}

/// unused:export for Go and Python. Go: an exported (capitalized) top-level function or type that no file of another
/// package references and whose name no Go file of another package mentions; skipped are package main, tests, generated
/// files, main/init/Test*, Benchmark*, Example*, Fuzz*, and every package of a module without a main package (a library
/// whose exports are its API) except its internal/ packages. Python: a public top-level function or class (no leading
/// underscore, no decorator, not in __all__) that no other file references and whose name no other Python file or config
/// file mentions; entry files and files no entry reaches are skipped.
fn syntax_exports(
    ws: &Workspace,
    facts: &Facts,
    severity: &str,
    skip: &HashSet<String>,
    all: &[String],
) -> Vec<FindingFact> {
    let languages = &facts.languages;
    let text: RefCell<HashMap<String, std::rc::Rc<str>>> = RefCell::new(HashMap::new());
    let read = |f: &str| -> std::rc::Rc<str> {
        if let Some(t) = text.borrow().get(f) {
            return t.clone();
        }
        let t: std::rc::Rc<str> = read_text(ws, f).unwrap_or_default().into();
        text.borrow_mut().insert(f.to_string(), t.clone());
        t
    };
    let lang_of = |f: &str| languages.get(f).map(String::as_str);
    let go_files: Vec<&String> = languages
        .iter()
        .filter(|(_, l)| *l == "go")
        .map(|(f, _)| f)
        .collect();
    let py_files: Vec<&String> = languages
        .iter()
        .filter(|(_, l)| *l == "python")
        .map(|(f, _)| f)
        .collect();
    if go_files.is_empty() && py_files.is_empty() {
        return Vec::new();
    }

    // Go: the scope of a use is the package (its directory); a module without a main package is a library
    let packages: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
    let go_package = |f: &str| -> Option<String> {
        if let Some(p) = packages.borrow().get(f) {
            return p.clone();
        }
        let p = skim_core::re!(r"^package\s+(\w+)", "m")
            .exec(&read(f))
            .and_then(|m| m.get(1));
        packages.borrow_mut().insert(f.to_string(), p.clone());
        p
    };
    let modules: Vec<String> = all
        .iter()
        .filter(|f| *f == "go.mod" || f.ends_with("/go.mod"))
        .map(|f| dir_of(f))
        .collect();
    let module_of = |f: &str| -> Option<String> {
        let mut m: Vec<&String> = modules
            .iter()
            .filter(|m| m.is_empty() || f.starts_with(&format!("{m}/")))
            .collect();
        m.sort_by_key(|a| std::cmp::Reverse(a.chars().count()));
        m.first().map(|s| (*s).clone())
    };
    let applications: HashSet<Option<String>> = go_files
        .iter()
        .filter(|f| !f.ends_with("_test.go") && go_package(f).as_deref() == Some("main"))
        .map(|f| module_of(f))
        .collect();
    let checked: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
    let go_checked = |f: &str| {
        if let Some(c) = checked.borrow().get(f) {
            return *c;
        }
        let c = if f.ends_with("_test.go")
            || go_package(f).as_deref() == Some("main")
            || skim_core::re!(r"^// Code generated .* DO NOT EDIT\.$", "m").test(&read(f))
        {
            false
        } else {
            applications.contains(&module_of(f)) || skim_core::re!(r"(^|/)internal/").test(f)
        };
        checked.borrow_mut().insert(f.to_string(), c);
        c
    };
    let scope_of = |f: &str| {
        if lang_of(f) == Some("go") {
            dir_of(f)
        } else {
            f.to_string()
        }
    };

    let candidates: Vec<&SymbolFact> = facts
        .symbols
        .iter()
        .filter(|s| {
            if !s.exported
                || !SYNTAX_EXPORT_KINDS.contains(&s.kind.as_str())
                || s.id[s.file.len() + 1..].contains('.')
                || skip.contains(&s.file)
            {
                return false;
            }
            match lang_of(&s.file) {
                Some("go") => {
                    !skim_core::re!(r"^(main|init)$|^(Test|Benchmark|Example|Fuzz)([A-Z_]|$)")
                        .test(&s.name)
                        && go_checked(&s.file)
                }
                Some("python") if s.decorators.is_empty() => {
                    let listed =
                        skim_core::re!(r"^__all__\s*(?::[^=]+)?=\s*[[(]([^\])]*)[\])]", "m")
                            .exec(&read(&s.file))
                            .and_then(|m| m.get(1));
                    match listed {
                        Some(l) if !l.is_empty() => {
                            !JsRegex::new(&format!("[\"']{}[\"']", s.name), "")
                                .map(|r| r.test(&l))
                                .unwrap_or(false)
                        }
                        _ => true,
                    }
                }
                _ => false,
            }
        })
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let by_id: HashMap<&str, &SymbolFact> =
        candidates.iter().map(|s| (s.id.as_str(), *s)).collect();
    let mut used: HashSet<&str> = HashSet::new();
    for u in &facts.uses {
        if let Some(s) = by_id.get(u.to_id.as_str())
            && scope_of(&u.file) != scope_of(&s.file)
        {
            used.insert(&s.id);
        }
    }
    for ep in &facts.entry_points {
        used.insert(&ep.symbol_id);
    }

    // a use the resolver cannot bind leaves no fact: a mention of the name where a use would be counts as one
    let names: HashSet<&str> = candidates
        .iter()
        .filter(|s| !used.contains(s.id.as_str()))
        .map(|s| s.name.as_str())
        .collect();
    let mut mentioned_in: HashMap<String, Vec<String>> = HashMap::new();
    if !names.is_empty() {
        let mut scan: Vec<&String> = go_files.iter().chain(py_files.iter()).copied().collect();
        scan.extend(all.iter().filter(|x| {
            skim_core::re!(r"\.(toml|cfg|ini|ya?ml)$|(^|/)(Procfile|Dockerfile)$").test(x)
        }));
        for f in scan {
            let t = read(f);
            let ws: BTreeSet<&str> = words(&t)
                .into_iter()
                .filter(|w| names.contains(w))
                .collect();
            for w in ws {
                mentioned_in
                    .entry(w.to_string())
                    .or_default()
                    .push(f.clone());
            }
        }
    }
    let mentioned_elsewhere = |s: &SymbolFact| {
        let go = lang_of(&s.file) == Some("go");
        mentioned_in.get(&s.name).is_some_and(|fs| {
            fs.iter().any(|f| {
                (if go {
                    lang_of(f) == Some("go")
                } else {
                    lang_of(f) != Some("go")
                }) && scope_of(f) != scope_of(&s.file)
            })
        })
    };

    // what binds to a candidate inside its own package (Go): the references the resolver recorded, outside its own body
    let mut inside: HashMap<&str, (usize, usize)> = HashMap::new();
    for u in &facts.uses {
        if let Some(s) = by_id.get(u.to_id.as_str())
            && lang_of(&s.file) == Some("go")
            && u.from_id != u.to_id
            && scope_of(&u.file) == scope_of(&s.file)
        {
            let e = inside.entry(&s.id).or_default();
            if u.file.ends_with("_test.go") {
                e.1 += 1;
            } else {
                e.0 += 1;
            }
        }
    }
    let mut out = Vec::new();
    for s in candidates {
        if used.contains(s.id.as_str()) || mentioned_elsewhere(s) {
            continue;
        }
        let go = lang_of(&s.file) == Some("go");
        let (in_code, in_tests) = inside.get(s.id.as_str()).copied().unwrap_or_default();
        // unexporting is the fix when the package itself uses the name; with no use at all, the declaration is the finding
        let visibility = if in_code > 0 {
            "package-internal"
        } else if in_tests > 0 {
            "test-only"
        } else {
            "unreferenced"
        };
        let loc = Location {
            file: s.file.clone(),
            start_line: s.range.start_line,
            end_line: s.range.start_line,
        };
        let what = if s.kind == "class" {
            "type"
        } else {
            "function"
        };
        let dir = dir_of(&s.file);
        let message = if go {
            let pkg = if dir.is_empty() { ".".to_string() } else { dir };
            let advice = match visibility {
                "package-internal" => "its own package uses it: unexport it",
                "test-only" => {
                    "only its own package's tests use it: unexport it, or remove it if the tests are its only use"
                }
                _ => {
                    "nothing in its package references it: remove it, or unexport it if it is reached in a way skim does not see"
                }
            };
            format!(
                "{what} {} is exported from package {pkg} but no other package uses it; {advice}",
                s.name
            )
        } else {
            format!(
                "{what} {} is public in {} but no other file uses it: make it private (_{}), or remove it if nothing uses it",
                s.name, s.file, s.name
            )
        };
        out.push(FindingFact {
            id: finding_id("unused:export", &loc, std::slice::from_ref(&s.id)),
            rule_id: "unused:export".into(),
            severity: severity.into(),
            message,
            location: loc,
            evidence: obj(if go {
                vec![
                    ("symbol", Value::str(display_target(&s.id))),
                    ("kind", Value::str(s.kind.clone())),
                    ("visibility", Value::str(visibility)),
                    ("packageReferences", Value::Number(in_code as f64)),
                    ("testReferences", Value::Number(in_tests as f64)),
                    (
                        "provenance",
                        provenance("scope", 0.75, SYNTAX_EXPORT_CAVEAT),
                    ),
                ]
            } else {
                vec![
                    ("symbol", Value::str(display_target(&s.id))),
                    ("kind", Value::str(s.kind.clone())),
                    (
                        "provenance",
                        provenance("scope", 0.75, SYNTAX_EXPORT_CAVEAT),
                    ),
                ]
            }),
        });
    }
    out
}

/// The severity of an enabled toggle rule, None when it is switched off.
pub fn toggle(config: &RulesConfig, key: &str) -> Option<String> {
    config.get(key).as_object().map(|o| {
        o.get("severity")
            .and_then(Value::as_str)
            .unwrap_or("warning")
            .to_string()
    })
}

pub fn unused_findings(
    ws: &Workspace,
    store: &Store,
    config: &RulesConfig,
) -> Result<Vec<FindingFact>, String> {
    let (unused_export, unused_file, unused_dependency) = (
        toggle(config, "unusedExport"),
        toggle(config, "unusedFile"),
        toggle(config, "unusedDependency"),
    );
    let (class_rule, enum_rule) = (
        toggle(config, "unusedClassMember"),
        toggle(config, "unusedEnumMember"),
    );
    if unused_export.is_none()
        && unused_file.is_none()
        && unused_dependency.is_none()
        && class_rule.is_none()
        && enum_rule.is_none()
    {
        return Ok(Vec::new());
    }
    let all = workspace_files(ws)?;
    let known: HashSet<String> = all.iter().cloned().collect();
    let tests = JsRegex::new(config.get("testFiles").as_str().unwrap_or_default(), "")?;
    let extra: Vec<JsRegex> = config
        .strings("entries")
        .iter()
        .map(|r| JsRegex::new(r, ""))
        .collect::<Result<_, _>>()?;
    let pkgs = manifests(ws, &all);
    let indexed = store.files().map_err(se)?;
    // the uses are the largest read: loaded on a connection of their own, beside the rest
    let uses_reader = store.reader().map_err(se)?;
    let (uses, loaded) = std::thread::scope(|scope| {
        let uses = uses_reader.map(|s| scope.spawn(move || s.list_uses()));
        let rest = (|| -> Result<_, String> {
            Ok((
                store.symbols().map_err(se)?,
                dynamic_member_targets(store)?,
                store.list_entry_points().map_err(se)?,
                import_edges(&store.import_facts().map_err(se)?),
            ))
        })();
        (uses.map(|h| h.join().expect("uses read")), rest)
    });
    let (symbols, dynamic, entry_points, edges): (_, _, _, Vec<ImportEdge>) = loaded?;
    let facts = Facts {
        languages: indexed
            .iter()
            .map(|f| (f.path.clone(), f.language.clone()))
            .collect(),
        symbols,
        uses: match uses {
            Some(u) => u.map_err(se)?,
            None => store.list_uses().map_err(se)?,
        },
        dynamic: dynamic.into_iter().collect(),
        entry_points,
    };
    let analyzed: HashSet<&str> = facts
        .symbols
        .iter()
        .filter(|s| s.kind == "module")
        .map(|s| s.file.as_str())
        .collect();
    let files: Vec<&FileFact> = indexed
        .iter()
        .filter(|f| {
            analyzed.contains(f.path.as_str())
                && (is_ts_family(&f.language) || f.language == "python")
        })
        .collect();

    let mut configs: Vec<(String, ConfigFacts)> = Vec::new();
    for path in all
        .iter()
        .filter(|f| is_config_file(f) && !f.ends_with("/package.json") && *f != "package.json")
    {
        if let Some(c) = config_facts(path, &read_text(ws, path).unwrap_or_default(), &known) {
            configs.push((path.clone(), c));
        }
    }
    for path in all.iter().filter(|f| is_convention_file(f)) {
        if let Some(c) = convention_facts(path, &read_text(ws, path).unwrap_or_default(), &known) {
            configs.push((path.clone(), c));
        }
    }
    let workspace = workspace_packages(ws, &all, &pkgs);
    let mut entries: HashSet<String> = HashSet::new();
    for m in &pkgs {
        entries.extend(manifest_entries(m, &known));
        let deps: HashSet<String> = DEPENDENCY_FIELDS
            .iter()
            .flat_map(|field| keys_of(&m.json, field))
            .collect();
        entries.extend(framework_entries(&m.dir, &deps, &all));
    }
    entries.extend(pyproject_entries(ws, &all, &known));
    // files a Go package embeds are read by the program at run time, files a bundler call or a Worker names are
    // loaded by their path: none is imported
    for path in all.iter().filter(|f| f.ends_with(".go")) {
        if let Some(text) = read_text(ws, path) {
            entries.extend(embedded_files(path, &text, &known));
        }
    }
    for f in &files {
        if !is_ts_family(&f.language) {
            continue;
        }
        let Some(text) = read_text(ws, &f.path) else {
            continue;
        };
        if (text.contains("entrypoints") || text.contains("entryPoints") || text.contains("Worker"))
            && let Some(b) = build_facts(&f.path, &text, &known)
        {
            entries.extend(b.built);
            entries.extend(b.workers);
        }
    }
    let mut locked = lockfile::Locked::default();
    for path in all
        .iter()
        .filter(|f| f.ends_with("bun.lock") || f.ends_with("package-lock.json"))
    {
        let l = lockfile::read(path, &read_text(ws, path).unwrap_or_default());
        locked.peers.extend(l.peers);
        for (k, v) in l.bins {
            locked.bins.entry(k).or_insert(v);
        }
    }
    for (_, c) in &configs {
        entries.extend(c.entries.iter().cloned());
    }
    for ep in &facts.entry_points {
        let end = ep
            .symbol_id
            .find('#')
            .unwrap_or_else(|| ep.symbol_id.char_indices().last().map_or(0, |(i, _)| i));
        entries.insert(ep.symbol_id[..end].to_string());
    }
    let default_entries = JsRegex::new(&DEFAULT_ENTRY_PATTERNS.join("|"), "")?;
    for f in &files {
        let script = f.language == "python"
            && skim_core::re!(r#"^if\s+__name__\s*==\s*["']__main__["']\s*:"#, "m")
                .test(&read_text(ws, &f.path).unwrap_or_default());
        if script
            || tests.test(&f.path)
            || default_entries.test(&f.path)
            || extra.iter().any(|re| re.test(&f.path))
        {
            entries.insert(f.path.clone());
        }
    }

    let mut next: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &edges {
        let Some(to) = e.to_file.as_deref() else {
            continue;
        };
        if to.is_empty() || to == e.from {
            continue;
        }
        next.entry(&e.from).or_default().push(to);
    }
    let mut reached: HashSet<&str> = entries.iter().map(String::as_str).collect();
    let mut queue: Vec<&str> = reached.iter().copied().collect();
    while let Some(f) = queue.pop() {
        for to in next.get(f).map(Vec::as_slice).unwrap_or(&[]) {
            if reached.insert(to) {
                queue.push(to);
            }
        }
    }
    let unreachable: Vec<String> = files
        .iter()
        .filter(|f| !reached.contains(f.path.as_str()))
        .map(|f| f.path.clone())
        .collect();
    let entry_count = entries.len();

    let mut out: Vec<FindingFact> = Vec::new();
    if let Some(severity) = &unused_file {
        for file in &unreachable {
            let loc = Location {
                file: file.clone(),
                start_line: 1,
                end_line: 1,
            };
            let mut imported_by: Vec<String> = edges
                .iter()
                .filter(|e| e.to_file.as_deref() == Some(file.as_str()) && e.from != *file)
                .map(|e| e.from.clone())
                .collect();
            js::sort_strings(&mut imported_by);
            out.push(FindingFact {
                id: finding_id("unused:file", &loc, &[format!("{file}#{MODULE_NAME}")]),
                rule_id: "unused:file".into(),
                severity: severity.clone(),
                message: format!("{file} is not reached through imports from any entry file ({entry_count} entry files: package.json entries and scripts, entry points, tests, conventional names, files tool configs name, entries in .skim-rules.yaml)"),
                location: loc,
                evidence: obj(vec![("file", Value::str(file.clone())), ("importedBy", Value::Array(imported_by.into_iter().map(Value::String).collect())), ("provenance", provenance("rule", 0.8, UNUSED_CAVEAT))]),
            });
        }
    }

    let unreachable_set: HashSet<String> = unreachable.iter().cloned().collect();
    if let Some(severity) = &unused_export {
        let file_of: HashMap<&str, &str> = facts
            .symbols
            .iter()
            .map(|s| (s.id.as_str(), s.file.as_str()))
            .collect();
        let mut used: HashSet<&str> = HashSet::new();
        for u in &facts.uses {
            if Some(u.file.as_str()) != file_of.get(u.to_id.as_str()).copied() {
                used.insert(&u.to_id);
            }
        }
        for ep in &facts.entry_points {
            used.insert(&ep.symbol_id);
        }
        let skip: HashSet<String> = entries
            .iter()
            .chain(unreachable_set.iter())
            .cloned()
            .collect();
        out.extend(syntax_exports(ws, &facts, severity, &skip, &all));
        let reportable: HashSet<&str> = files
            .iter()
            .filter(|f| is_ts_family(&f.language))
            .map(|f| f.path.as_str())
            .collect();
        for s in facts.symbols.iter() {
            if !s.exported
                || !EXPORT_KINDS.contains(&s.kind.as_str())
                || s.id[s.file.len() + 1..].contains('.')
            {
                continue;
            }
            if !reportable.contains(s.file.as_str())
                || skip.contains(&s.file)
                || is_declaration(&s.file)
                || used.contains(s.id.as_str())
            {
                continue;
            }
            let loc = Location {
                file: s.file.clone(),
                start_line: s.range.start_line,
                end_line: s.range.start_line,
            };
            out.push(FindingFact {
                id: finding_id("unused:export", &loc, std::slice::from_ref(&s.id)),
                rule_id: "unused:export".into(),
                severity: severity.clone(),
                message: format!("{} {} is exported from {} but no other file uses it: remove the export, or the code if nothing uses it", s.kind, s.name, s.file),
                location: loc,
                evidence: obj(vec![("symbol", Value::str(display_target(&s.id))), ("kind", Value::str(s.kind.clone())), ("provenance", provenance("type", 0.9, UNUSED_CAVEAT))]),
            });
        }
    }

    if let Some(severity) = &unused_dependency {
        let cross_imports = workspace.cross_imports(&edges);
        for m in &pkgs {
            let owned = |file: &str| {
                file.starts_with(&m.dir)
                    && !pkgs.iter().any(|o| {
                        !std::ptr::eq(o, m)
                            && o.dir.len() > m.dir.len()
                            && o.dir.starts_with(&m.dir)
                            && file.starts_with(&o.dir)
                    })
            };
            let mut imported: HashSet<String> = edges
                .iter()
                .filter(|e| e.to_package.is_some() && owned(&e.from))
                .filter_map(|e| e.to_package.clone())
                .collect();
            // a workspace package installed as a link resolves to its files: the import names the package it is in
            imported.extend(
                cross_imports
                    .iter()
                    .filter(|(dir, _)| *dir == m.dir)
                    .map(|(_, name)| name.clone()),
            );
            let style_import = skim_core::re!(
                r#"@(?:import|plugin|use|forward)\s+(?:url\(\s*)?["']([^"'./][^"']*)["']"#
            );
            for f in all
                .iter()
                .filter(|f| skim_core::re!(r"\.(css|scss|sass|less|pcss)$").test(f) && owned(f))
            {
                let text = read_text(ws, f).unwrap_or_default();
                let mut at = 0;
                while let Some(c) = style_import.exec_at(&text, at) {
                    imported.insert(package_name(&c.get(1).unwrap_or_default()));
                    at = c.end().max(at + 1);
                }
            }
            let abs_dir = npath::dirname(&ws.abs_path(&m.path)?);
            let options = tsconfig_options(&npath::join(&[&abs_dir, "tsconfig.json"]));
            let ts_types = strings(options.get("types"));
            let jsx = options.get("jsx").and_then(Value::as_str).map(js::to_lower);
            if matches!(jsx.as_deref(), Some("react-jsx" | "react-jsxdev"))
                && all
                    .iter()
                    .any(|f| skim_core::re!(r"\.[jt]sx$").test(f) && owned(f))
            {
                imported.insert(
                    options
                        .get("jsxImportSource")
                        .and_then(Value::as_str)
                        .unwrap_or("react")
                        .to_string(),
                );
            }
            let words: HashSet<String> = script_words(&m.json).into_iter().collect();
            let named: HashSet<&String> = configs
                .iter()
                .filter(|(f, _)| owned(f) || is_workflow(f))
                .flat_map(|(_, c)| c.packages.iter())
                .collect();
            let bins = |pkg: &str| -> Vec<String> {
                if let Some(local) = workspace.by_name(pkg) {
                    return match local.json.get("bin") {
                        Some(Value::String(_)) => {
                            vec![skim_core::re!(r"^@[^/]+/").replace_first(pkg, "")]
                        }
                        _ => keys_of(&local.json, "bin"),
                    };
                }
                let json = read_json(&npath::join(&[
                    &abs_dir,
                    "node_modules",
                    pkg,
                    "package.json",
                ]));
                if json.is_none()
                    && let Some(b) = locked.bins.get(pkg)
                {
                    return b.clone();
                }
                // the unscoped name is the bin of most CLI packages, and the only one known when neither node_modules
                // nor a lockfile says
                match json {
                    Some(j) if !matches!(j.get("bin"), Some(Value::String(_))) => {
                        keys_of(&j, "bin")
                    }
                    _ => vec![skim_core::re!(r"^@[^/]+\/").replace_first(pkg, "")],
                }
            };
            fn is_used(
                pkg: &str,
                imported: &HashSet<String>,
                ts_types: &[String],
                words: &HashSet<String>,
                named: &HashSet<&String>,
                bins: &dyn Fn(&str) -> Vec<String>,
                peers: &HashSet<String>,
            ) -> bool {
                // a package some locked dependency lists as a peer is one the project must install itself
                if imported.contains(pkg)
                    || ts_types.iter().any(|t| t == pkg)
                    || peers.contains(pkg)
                {
                    return true;
                }
                if let Some(typed) = skim_core::re!(r"^@types\/(.+)$")
                    .exec(pkg)
                    .and_then(|m| m.get(1))
                {
                    let of = if typed.contains("__") {
                        format!("@{}", typed.replacen("__", "/", 1))
                    } else {
                        typed.clone()
                    };
                    if is_used(&of, imported, ts_types, words, named, bins, peers)
                        || ts_types.contains(&typed)
                        || (typed == "node" && imported.iter().any(|p| p.starts_with("node:")))
                    {
                        return true;
                    }
                }
                words.contains(pkg)
                    || bins(pkg).iter().any(|b| words.contains(b))
                    || named.iter().any(|n| n.as_str() == pkg)
            }
            for field in DEPENDENCY_FIELDS {
                let mut pkgs_of = keys_of(&m.json, field);
                js::sort_strings(&mut pkgs_of);
                for pkg in pkgs_of {
                    if is_used(
                        &pkg,
                        &imported,
                        &ts_types,
                        &words,
                        &named,
                        &bins,
                        &locked.peers,
                    ) {
                        continue;
                    }
                    let line = line_of_key(&m.text, &pkg);
                    let loc = Location {
                        file: m.path.clone(),
                        start_line: line,
                        end_line: line,
                    };
                    out.push(FindingFact {
                        id: finding_id("unused:dependency", &loc, &[format!("ext:{pkg}#{MODULE_NAME}")]),
                        rule_id: "unused:dependency".into(),
                        severity: severity.clone(),
                        message: format!("{pkg} is listed in {field} of {} but no file imports it, no script runs it and no config file names it", m.path),
                        location: loc,
                        evidence: obj(vec![("package", Value::str(pkg.clone())), ("field", Value::str(*field)), ("manifest", Value::str(m.path.clone())), ("provenance", provenance("rule", 0.8, UNUSED_CAVEAT))]),
                    });
                }
            }
        }
    }
    out.extend(member_findings(&MemberContext {
        ws,
        facts: &facts,
        class_rule,
        enum_rule,
        pkgs: &pkgs,
        known: &known,
        unreachable: &unreachable_set,
    }));
    Ok(out)
}
