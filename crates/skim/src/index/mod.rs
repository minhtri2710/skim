//! Incremental index of a workspace (src/index/indexer.ts): per project, a plan from the stat cache and Merkle
//! hashes over the import graph, then one transaction that re-extracts changed files and rebuilds the links.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use crate::js::{self, Value};
use crate::jsre::JsRegex;
use crate::lang::{self, Lang, layout::PackageLayout};
use crate::link::{Links, build_links};
use crate::manifests::ManifestIndex;
use crate::merkle::merkle_hashes;
use crate::model::{
    EdgeFact, EffectFact, EntryPointFact, FileFact, ProjectFact, RefFact, SymbolFact, sha256,
};
use crate::store::{FileStat, SCHEMA_VERSION, Store, StoreError};
use crate::workspace::{Workspace, WorkspaceProject, discover_files};
use crate::{fsx, lsp, npath};

/// Bump when extraction output changes for unchanged input, so every file is re-extracted once.
pub const EXTRACTOR_VERSION: i64 = 17;
const LOCKFILES: &[&str] = &[
    "package-lock.json",
    "bun.lock",
    "bun.lockb",
    "yarn.lock",
    "pnpm-lock.yaml",
];
/// A file whose size and mtime match its stat cache entry is trusted unchanged only when its mtime is this much
/// older than the moment it was last read (git's racily-clean rule).
pub const RACY_MS: f64 = 2000.0;
/// The TypeScript version whose semantics the type frontend implements (its libs are embedded).
pub const TS_VERSION: &str = "5.9.3";
/// Grammar package versions of the reference build, folded into index hashes.
pub const GRAMMAR_VERSION: &str = "0.3.1+0.1.13+lua0.4.1+scala0.24.0";

static PACKAGE_JSON: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(^|\/)package\.json$", "").unwrap());
static SYNTAX_SALT: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(^|\/)(go\.mod|Cargo\.toml)$", "").unwrap());
/// What bun:sqlite threw for a file language that is not a string (an extension naming an Object.prototype member).
const BINDING_ERROR: &str = "Binding expected string, TypedArray, boolean, number, bigint or null";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexReport {
    pub scanned: usize,
    pub reextracted: Vec<String>,
    pub removed: Vec<String>,
    pub symbols: i64,
    pub edges: i64,
    pub effects: i64,
    pub entry_points: i64,
    pub services: i64,
    pub routes: i64,
    pub links: usize,
    pub warnings: Vec<String>,
    pub caveats: Vec<String>,
    pub lsp_requests: i64,
    pub read: Vec<String>,
}

impl IndexReport {
    pub fn to_js(&self) -> Value {
        let strs = |v: &[String]| Value::Array(v.iter().cloned().map(Value::String).collect());
        let n = |x: f64| Value::Number(x);
        Value::Object(
            [
                ("scanned", n(self.scanned as f64)),
                ("reextracted", strs(&self.reextracted)),
                ("removed", strs(&self.removed)),
                ("symbols", n(self.symbols as f64)),
                ("edges", n(self.edges as f64)),
                ("effects", n(self.effects as f64)),
                ("entryPoints", n(self.entry_points as f64)),
                ("services", n(self.services as f64)),
                ("routes", n(self.routes as f64)),
                ("links", n(self.links as f64)),
                ("warnings", strs(&self.warnings)),
                ("caveats", strs(&self.caveats)),
                ("lspRequests", n(self.lsp_requests as f64)),
                ("read", strs(&self.read)),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        )
    }
}

/// The facts one file contributes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileFacts {
    pub symbols: Vec<SymbolFact>,
    pub edges: Vec<EdgeFact>,
    pub refs: Vec<RefFact>,
    pub effects: Vec<EffectFact>,
    pub entry_points: Vec<EntryPointFact>,
    pub lsp_sites: Vec<lsp::LspSite>,
    /// The file has an effect without a kind, which the store refuses (frontend::KINDLESS_EFFECT_ERROR).
    pub kindless_effect: bool,
}

/// The analysis of one workspace project, built from its discovered files.
pub trait ProjectFrontend {
    /// True for a TS/JS file some program of the project includes.
    fn is_project_file(&self, file: &str) -> bool;
    /// Non-source inputs of the programs (tsconfig.json, ambient declarations) as sorted logical paths.
    fn ambient_files(&self) -> Vec<String>;
    /// Project files a file imports; text is the file's content when the indexer read it this run.
    fn imported_files(
        &mut self,
        file: &str,
        lang: &str,
        text: &mut Option<String>,
    ) -> Result<Vec<String>, String>;
    /// Extracts the changed files, handing each file's facts to emit as soon as they are built.
    fn extract(
        &mut self,
        changed: &[String],
        languages: &HashMap<String, Lang>,
        emit: &mut dyn FnMut(&str, FileFacts) -> Result<(), String>,
    ) -> Result<(), String>;
}

/// What a language server pass reports back.
pub struct LspOutcome {
    pub edges: Vec<EdgeFact>,
    /// edge_key()s of scope edges the answers supersede.
    pub superseded: HashSet<String>,
    pub caveats: Vec<String>,
    pub requests: i64,
}

/// The extraction backends of a run.
pub trait Frontends {
    fn project<'a>(
        &'a self,
        ws: &'a Workspace,
        wp: &'a WorkspaceProject,
        discovered: &[String],
    ) -> Result<Box<dyn ProjectFrontend + 'a>, String>;
    /// Resolves call sites with language servers (called only when lsp.enabled and a site exists).
    fn resolve_lsp(
        &self,
        ws: &Workspace,
        store: &Store,
        wp: &WorkspaceProject,
        ctx: &LspContext,
        sites: &[lsp::LspSite],
    ) -> Result<LspOutcome, String>;
}

/// The index run's view of a project for the language-server pass.
pub struct LspContext<'a> {
    pub facts: &'a HashMap<String, FileFacts>,
    pub content_hashes: &'a HashMap<String, String>,
    pub languages: &'a HashMap<String, Lang>,
}

struct ProjectPlan<'a> {
    wp: &'a WorkspaceProject,
    frontend: Box<dyn ProjectFrontend + 'a>,
    files: Vec<String>,
    discovered: Vec<String>,
    languages: HashMap<String, Lang>,
    merkle: HashMap<String, String>,
    content_hashes: HashMap<String, String>,
    changed: Vec<String>,
    /// In file order.
    stats: Vec<FileStat>,
    read: Vec<String>,
}

struct Stored {
    merkle: HashMap<String, String>,
    content_hashes: HashMap<String, String>,
    stats: HashMap<String, FileStat>,
}

struct Plan<'a> {
    projects: Vec<ProjectPlan<'a>>,
    changed: Vec<String>,
    removed: Vec<String>,
    stored: HashMap<String, FileStat>,
}

fn se(e: StoreError) -> String {
    e.to_string()
}

fn json_strings(v: &[String]) -> String {
    format!(
        "[{}]",
        v.iter().map(|s| js::quote(s)).collect::<Vec<_>>().join(",")
    )
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

/// Input outside the import graph that changes extraction results for every file of a project.
fn global_salt(
    wp: &WorkspaceProject,
    ambient: &[String],
    all: &[String],
    ws: &Workspace,
    manifests: &ManifestIndex,
) -> Result<String, String> {
    let lockfiles = LOCKFILES
        .iter()
        .filter(|f| Path::new(&npath::join(&[&wp.root, f])).exists())
        .map(|f| format!("{}{f}", wp.prefix));
    let package_jsons = all.iter().filter(|f| PACKAGE_JSON.test(f)).cloned();
    let compile_dbs = lang::compile_db::FILES
        .iter()
        .find(|f| Path::new(&npath::join(&[&wp.root, f])).is_file())
        .map(|f| format!("{}{f}", wp.prefix));
    let syntax = all.iter().filter(|f| SYNTAX_SALT.test(f)).cloned();
    let mut inputs: Vec<String> = Vec::new();
    for f in ambient
        .iter()
        .cloned()
        .chain(lockfiles)
        .chain(package_jsons)
        .chain(compile_dbs)
        .chain(syntax)
    {
        if !inputs.contains(&f) {
            inputs.push(f);
        }
    }
    js::sort_strings(&mut inputs);
    let mut outer = Vec::new();
    for abs in manifests.root_manifests(&wp.prefix)? {
        if ws.from_absolute(&abs).is_none() {
            let text = fsx::read_utf8(Path::new(&abs))?;
            outer.push(format!(
                "[{},{}]",
                js::quote(&npath::relative(&ws.root, &abs)),
                js::quote(&sha256(&text))
            ));
        }
    }
    let mut hashed = Vec::new();
    for f in &inputs {
        let text = fsx::read_utf8(Path::new(&wp.abs_path(&f[wp.prefix.len()..])))?;
        hashed.push(format!("[{},{}]", js::quote(f), js::quote(&sha256(&text))));
    }
    let lsp_salt = lsp::lsp_salt(ws.config.get("lsp"))?;
    let json = format!(
        "[[{}],{SCHEMA_VERSION},{EXTRACTOR_VERSION},{},{},{},{},{},{},[{}]]",
        outer.join(","),
        js::quote(TS_VERSION),
        js::quote(GRAMMAR_VERSION),
        ws.config.get("effects").to_json(),
        ws.config.get("entryPoints").to_json(),
        ws.config.get("exoticRequireStrings").to_json(),
        js::quote(&lsp_salt),
        hashed.join(",")
    );
    Ok(sha256(&json))
}

/// Union of two sorted lists, sorted, without duplicates.
fn merge_sorted(a: Vec<String>, b: Vec<String>) -> Vec<String> {
    if a.is_empty() {
        return b;
    }
    if b.is_empty() {
        return a;
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for x in a.into_iter().chain(b) {
        if seen.insert(x.clone()) {
            out.push(x);
        }
    }
    js::sort_strings(&mut out);
    out
}

fn plan_project<'a>(
    ws: &'a Workspace,
    wp: &'a WorkspaceProject,
    fe: &'a dyn Frontends,
    stored: &Stored,
) -> Result<ProjectPlan<'a>, String> {
    let discovered = discover_files(ws, wp)?;
    let mut frontend = fe.project(ws, wp, &discovered)?;
    let all: Vec<String> = discovered
        .iter()
        .map(|f| format!("{}{f}", wp.prefix))
        .collect();
    let mut languages: HashMap<String, Lang> = HashMap::new();
    for f in &all {
        let Some(l) = lang::language_of(f) else {
            continue;
        };
        // TS/JS files outside the programs (e.g. not in any tsconfig) are not analyzed
        if !lang::is_typescript_family(Some(l)) || frontend.is_project_file(f) {
            languages.insert(f.clone(), l);
        }
    }
    let mut files: Vec<String> = languages.keys().cloned().collect();
    js::sort_strings(&mut files);
    let layout = PackageLayout::new(&all);
    let manifests = ManifestIndex::new(ws);
    let salt = global_salt(wp, &frontend.ambient_files(), &all, ws, &manifests)?;
    let deps_key = sha256(&format!(
        "[{},{},{}]",
        js::quote(&salt),
        json_strings(&all),
        json_strings(&files)
    ));
    let mut content_hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut imports: HashMap<String, Vec<String>> = HashMap::new();
    let mut stats = Vec::new();
    let mut read = Vec::new();
    for file in &files {
        let checked_ms = now_ms();
        let abs = wp.abs_path(&file[wp.prefix.len()..]);
        let st = fsx::stat(Path::new(&abs))?;
        let (size, mtime_ms) = (st.len() as f64, fsx::mtime_ms(&st));
        let prev = stored.stats.get(file);
        let prev_hash = stored.content_hashes.get(file);
        let trusted = match (prev, prev_hash) {
            (Some(p), Some(_)) => {
                p.size == size && p.mtime_ms == mtime_ms && mtime_ms + RACY_MS <= p.checked_ms
            }
            _ => false,
        };
        let mut text: Option<String> = None;
        let hash = if trusted {
            prev_hash.unwrap().clone()
        } else {
            let t = fsx::read_utf8(Path::new(&abs))?;
            let h = sha256(&t);
            text = Some(t);
            read.push(file.clone());
            h
        };
        let l = languages[file];
        let deps = match prev {
            Some(p) if Some(&hash) == prev_hash && p.deps_key == deps_key => p.deps.clone(),
            _ => match l {
                Lang::Known(name)
                    if lang::is_typescript_family(Some(l)) || lang::is_syntax_language(Some(l)) =>
                {
                    if text.is_none() && lang::is_typescript_family(Some(l)) {
                        text = Some(fsx::read_utf8(Path::new(&abs))?);
                    }
                    frontend.imported_files(file, name, &mut text)?
                }
                _ => Vec::new(),
            },
        };
        content_hashes.insert(file.clone(), hash);
        imports.insert(file.clone(), deps.clone());
        stats.push(FileStat {
            path: file.clone(),
            size,
            mtime_ms,
            checked_ms: if trusted {
                prev.unwrap().checked_ms
            } else {
                checked_ms
            },
            deps_key: deps_key.clone(),
            deps,
        });
    }
    // package siblings are derived per file while numbering: stored, they are quadratic in the files of one package
    let edges_of = |file: &str| match languages[file] {
        Lang::Known(name) if lang::is_syntax_language(Some(languages[file])) => {
            merge_sorted(imports[file].clone(), layout.siblings(file, name))
        }
        _ => imports[file].clone(),
    };
    let merkle = merkle_hashes(&content_hashes, edges_of, &salt);
    let changed: Vec<String> = files
        .iter()
        .filter(|f| stored.merkle.get(*f) != merkle.get(*f))
        .cloned()
        .collect();
    Ok(ProjectPlan {
        wp,
        frontend,
        files,
        discovered: all,
        languages,
        merkle,
        content_hashes: content_hashes.into_iter().collect(),
        changed,
        stats,
        read,
    })
}

fn plan<'a>(ws: &'a Workspace, store: &Store, fe: &'a dyn Frontends) -> Result<Plan<'a>, String> {
    let rows = store.list_files().map_err(se)?;
    let stored = Stored {
        merkle: rows
            .iter()
            .map(|f| (f.path.clone(), f.merkle_hash.clone()))
            .collect(),
        content_hashes: rows
            .iter()
            .map(|f| (f.path.clone(), f.content_hash.clone()))
            .collect(),
        stats: store
            .list_file_stats()
            .map_err(se)?
            .into_iter()
            .map(|s| (s.path.clone(), s))
            .collect(),
    };
    let mut projects = Vec::new();
    for p in &ws.projects {
        projects.push(plan_project(ws, p, fe, &stored)?);
    }
    let current: HashSet<&String> = projects.iter().flat_map(|p| &p.files).collect();
    let mut changed: Vec<String> = projects
        .iter()
        .flat_map(|p| p.changed.iter().cloned())
        .collect();
    js::sort_strings(&mut changed);
    let mut removed: Vec<String> = rows
        .iter()
        .map(|f| f.path.clone())
        .filter(|f| !current.contains(f))
        .collect();
    js::sort_strings(&mut removed);
    Ok(Plan {
        projects,
        changed,
        removed,
        stored: stored.stats,
    })
}

fn same_stat(a: &FileStat, b: &FileStat) -> bool {
    a.size == b.size
        && a.mtime_ms == b.mtime_ms
        && a.checked_ms == b.checked_ms
        && a.deps_key == b.deps_key
        && a.deps == b.deps
}

fn same_projects(ws: &Workspace, store: &Store) -> Result<bool, String> {
    let js_of = |ps: Vec<(String, String)>| {
        format!(
            "[{}]",
            ps.iter()
                .map(|(n, p)| format!("{{\"name\":{},\"path\":{}}}", js::quote(n), js::quote(p)))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let stored = store
        .list_projects()
        .map_err(se)?
        .into_iter()
        .map(|p| (p.name, p.path))
        .collect();
    let live = ws
        .projects
        .iter()
        .map(|p| (p.name.clone(), p.path.clone()))
        .collect();
    Ok(js_of(stored) == js_of(live))
}

/// True when the stored index does not match the workspace on disk.
pub fn is_stale(ws: &Workspace, store: &Store, fe: &dyn Frontends) -> Result<bool, String> {
    let p = plan(ws, store, fe)?;
    Ok(!p.changed.is_empty() || !p.removed.is_empty() || !same_projects(ws, store)?)
}

/// Replaces uncertain scope call edges of the re-extracted files by language-server answers.
fn with_lsp(
    ws: &Workspace,
    store: &Store,
    fe: &dyn Frontends,
    pp: &ProjectPlan,
    facts: &mut HashMap<String, FileFacts>,
) -> Result<(Vec<String>, i64), String> {
    let sites: Vec<lsp::LspSite> = pp
        .changed
        .iter()
        .flat_map(|f| facts[f].lsp_sites.clone())
        .collect();
    if sites.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let ctx = LspContext {
        facts,
        content_hashes: &pp.content_hashes,
        languages: &pp.languages,
    };
    let result = fe.resolve_lsp(ws, store, pp.wp, &ctx, &sites)?;
    for file in &pp.changed {
        let own: Vec<EdgeFact> = result
            .edges
            .iter()
            .filter(|e| &e.provenance.file == file)
            .cloned()
            .collect();
        if own.is_empty() {
            continue;
        }
        let ff = facts.get_mut(file).unwrap();
        ff.edges.retain(|e| {
            !result.superseded.contains(&lsp::edge_key(
                &e.from_id,
                &e.to_id,
                &e.kind,
                e.provenance.start_line,
            ))
        });
        ff.edges.extend(own);
    }
    Ok((result.caveats, result.requests))
}

/// Incremental, idempotent index of every project of the workspace in one transaction: a failure keeps the
/// previous index.
pub fn index_workspace(
    ws: &Workspace,
    store: &Store,
    fe: &dyn Frontends,
) -> Result<IndexReport, String> {
    let mut p = plan(ws, store, fe)?;
    let mut caveats: Vec<String> = Vec::new();
    for pp in &p.projects {
        caveats.extend(lang::compile_db::load(&pp.wp.root, &pp.wp.prefix).caveats);
    }
    let mut lsp_requests = 0;
    let lsp_enabled = matches!(
        ws.config
            .get("lsp")
            .as_object()
            .and_then(|o| o.get("enabled")),
        Some(Value::Bool(true))
    );
    let mut extracted: Option<Vec<HashMap<String, FileFacts>>> = None;
    if lsp_enabled {
        let mut all = Vec::new();
        for pp in &mut p.projects {
            let mut facts: HashMap<String, FileFacts> = HashMap::new();
            let changed = pp.changed.clone();
            pp.frontend
                .extract(&changed, &pp.languages, &mut |file, ff| {
                    facts.insert(file.to_string(), ff);
                    Ok(())
                })?;
            let (c, r) = with_lsp(ws, store, fe, pp, &mut facts)?;
            caveats.extend(c);
            lsp_requests += r;
            all.push(facts);
        }
        extracted = Some(all);
    }
    let mut links: Option<Links> = None;
    store
        .transaction(|| -> Result<(), StoreError> {
            // edges and entry points may reference symbols of changed files written later
            store.defer_foreign_keys()?;
            for wp in &ws.projects {
                store.upsert_project(&ProjectFact {
                    name: wp.name.clone(),
                    path: wp.path.clone(),
                })?;
            }
            for file in p.removed.iter().chain(&p.changed) {
                store.delete_facts_for_file(file)?;
            }
            let live: HashSet<&str> = ws.projects.iter().map(|wp| wp.name.as_str()).collect();
            for old in store.list_projects()? {
                if !live.contains(old.name.as_str()) {
                    store.delete_project(&old.name)?;
                }
            }
            match &extracted {
                Some(all) => {
                    for (pp, facts) in p.projects.iter().zip(all) {
                        let view = PlanView {
                            wp: pp.wp,
                            languages: &pp.languages,
                            content_hashes: &pp.content_hashes,
                            merkle: &pp.merkle,
                        };
                        for file in &pp.changed {
                            view.write(store, file, &facts[file])?;
                        }
                    }
                }
                None => {
                    for pp in &mut p.projects {
                        let changed = pp.changed.clone();
                        let languages = pp.languages.clone();
                        let (wp, ch, mk) = (pp.wp, &pp.content_hashes, &pp.merkle);
                        let view = PlanView {
                            wp,
                            languages: &languages,
                            content_hashes: ch,
                            merkle: mk,
                        };
                        pp.frontend.extract(&changed, &languages, &mut |file, ff| {
                            view.write(store, file, &ff).map_err(|e| e.to_string())
                        })?;
                    }
                }
            }
            // the stat cache of every indexed file: rewritten when re-extracted or its stat moved
            let changed: HashSet<&String> = p.changed.iter().collect();
            for pp in &p.projects {
                for s in &pp.stats {
                    let prev = p.stored.get(&s.path);
                    if changed.contains(&s.path) || prev.is_none_or(|prev| !same_stat(prev, s)) {
                        store.upsert_file_stat(s)?;
                    }
                }
            }
            // links span services, so any change can add or remove one: rebuilt from the stored facts every time
            let mut discovered: Vec<String> = p
                .projects
                .iter()
                .flat_map(|pp| pp.discovered.iter().cloned())
                .collect();
            js::sort_strings(&mut discovered);
            let l = build_links(ws, store, &discovered)?;
            store.replace_links(&l.services, &l.routes, &l.edges)?;
            links = Some(l);
            Ok(())
        })
        .map_err(se)?;
    let counts: HashMap<&str, i64> = store.counts().map_err(se)?.into_iter().collect();
    let links = links.unwrap();
    let mut read: Vec<String> = p
        .projects
        .iter()
        .flat_map(|pp| pp.read.iter().cloned())
        .collect();
    js::sort_strings(&mut read);
    Ok(IndexReport {
        scanned: p.projects.iter().map(|pp| pp.files.len()).sum(),
        reextracted: p.changed,
        removed: p.removed,
        symbols: counts["symbols"],
        edges: counts["edges"],
        effects: counts["effects"],
        entry_points: counts["entry_points"],
        services: counts["services"],
        routes: counts["routes"],
        links: links.edges.len(),
        warnings: links.warnings,
        caveats,
        lsp_requests,
        read,
    })
}

/// The parts of a project plan writing a file's facts needs, borrowed apart from its frontend.
struct PlanView<'a> {
    wp: &'a WorkspaceProject,
    languages: &'a HashMap<String, Lang>,
    content_hashes: &'a HashMap<String, String>,
    merkle: &'a HashMap<String, String>,
}

impl PlanView<'_> {
    fn write(&self, store: &Store, file: &str, ff: &FileFacts) -> Result<(), StoreError> {
        let Some(language) = self.languages[file].name() else {
            return Err(StoreError::Failed(BINDING_ERROR.into()));
        };
        store.upsert_file(&FileFact {
            path: file.to_string(),
            project: self.wp.name.clone(),
            language: language.to_string(),
            content_hash: self.content_hashes[file].clone(),
            merkle_hash: self.merkle[file].clone(),
        })?;
        for s in &ff.symbols {
            store.upsert_symbol(s)?;
        }
        for e in &ff.edges {
            store.upsert_edge(e)?;
        }
        for r in &ff.refs {
            store.upsert_ref(r)?;
        }
        for e in &ff.effects {
            store.upsert_effect(e)?;
        }
        if ff.kindless_effect {
            return Err(StoreError::Failed(frontend::KINDLESS_EFFECT_ERROR.into()));
        }
        for e in &ff.entry_points {
            store.upsert_entry_point(e)?;
        }
        Ok(())
    }
}

pub mod frontend;

#[cfg(test)]
mod tests;
