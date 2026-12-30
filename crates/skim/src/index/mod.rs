//! Incremental index of a workspace (src/index/indexer.ts): per project, a plan from the stat cache and Merkle
//! hashes over the import graph, then one transaction that re-extracts changed files and rebuilds the links.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use crate::blast::git::remove_revisions;
use crate::extract::{modules, program::outside_path};
use crate::lang::{
    self, Lang,
    layout::{PackageGroup, PackageLayout},
};
use crate::link::{Links, build_links, links_inputs_key};
use crate::manifests::ManifestIndex;
use crate::nav::files::not_indexed;
use crate::reads::{self, Reads, touched_since};
use crate::scan::conceal::{Concealer, Files, Learnt, policy, unread};
use crate::store::search::doc_comment;
use crate::store::{FileStat, OtherFile, SCHEMA_VERSION, Store, StoreError};
use crate::workspace::{Workspace, WorkspaceProject, discover_files, unlisted_env_files};
use crate::{fsx, lsp, npath};
use skim_core::js::{self, Value};
use skim_core::jsre::JsRegex;
use skim_core::merkle::{Hashes, merkle_hashes};
use skim_core::model::{
    EdgeFact, EffectFact, EntryPointFact, FileFact, ProjectFact, RefFact, SymbolFact, sha256,
};

/// Bump when extraction output changes for unchanged input, so every file is re-extracted once.
pub const EXTRACTOR_VERSION: i64 = 30;
const LOCKFILES: &[&str] = &[
    "package-lock.json",
    "bun.lock",
    "bun.lockb",
    "yarn.lock",
    "pnpm-lock.yaml",
];
/// A file whose size, mtime, ctime and inode match its stat cache entry is trusted unchanged only when its mtime is
/// this much older than the moment it was last read (git's racily-clean rule).
pub const RACY_MS: f64 = 2000.0;
/// The TypeScript version whose semantics the type frontend implements (its libs are embedded).
pub const TS_VERSION: &str = "5.9.3";
/// Grammar package versions of the reference build, folded into index hashes.
pub const GRAMMAR_VERSION: &str = "0.3.1+0.1.13+lua0.4.1+scala0.24.0+crates2";

static PACKAGE_JSON: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(^|\/)package\.json$", "").unwrap());
static SYNTAX_SALT: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(^|\/)(go\.mod|Cargo\.toml)$", "").unwrap());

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
    /// The links of the workspace differ from those the index stored before this run.
    pub relinked: bool,
    /// The generation of the indexed facts this report describes (meta.generation, written in the same transaction as
    /// the facts): what is derived from the facts of another generation is stale, whichever connection wrote them.
    pub generation: u64,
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
    /// sha256 of the file's text the facts were extracted from, as fsx::read_utf8 reads it; None when the facts do
    /// not depend on the text.
    pub source_hash: Option<String>,
    /// What other files extracted against this one can see of it (extract::symbols::interface_hash); None when
    /// they see all of its content.
    pub interface_hash: Option<String>,
}

/// The analysis of one workspace project, built from its discovered files.
pub trait ProjectFrontend {
    /// True for a TS/JS file some program of the project includes.
    fn is_project_file(&self, file: &str) -> bool;
    /// Non-source inputs of the programs (tsconfig.json, ambient declarations) as sorted logical paths.
    fn ambient_files(&self) -> Vec<String>;
    /// Inputs of the programs outside the project (configs its configs extend) as sorted absolute paths.
    fn outer_files(&self) -> Vec<String>;
    /// The declaration files among the ambient ones that no config of a program lists, sorted.
    fn loose_files(&self) -> Vec<String>;
    /// What was read for the project so far; None for a frontend that reads nothing.
    fn reads(&self) -> Option<&Reads>;
    /// What a file imports: project files, and what extract::modules names besides them; text is the file's
    /// content when the indexer read it this run.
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
    /// Files whose text on disk is no longer the one the run planned; nothing was asked or cached for them.
    pub changed: Vec<String>,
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
    files: Vec<String>,
    discovered: Vec<String>,
    languages: HashMap<String, Lang>,
    merkle: HashMap<String, String>,
    content_hashes: HashMap<String, String>,
    /// The files to extract in the current round: those whose content changed or whose facts key moved.
    changed: Vec<String>,
    /// Every file extracted so far, in this run.
    extracted: BTreeSet<String>,
    /// Files whose Merkle hash differs from the stored one.
    moved: Vec<String>,
    /// In file order.
    stats: Vec<FileStat>,
    read: Vec<String>,
    keys: KeyGraph,
    /// The hash of every text the keys name, by absolute path; empty for a file that could not be read.
    named: BTreeMap<String, String>,
    /// The facts keys the files have now, given the interfaces extracted so far.
    facts_key: HashMap<String, String>,
}

impl ProjectPlan<'_> {
    /// The files read that no key names and that were changed since a time in ms, or are gone: one can have been put
    /// where an import looks after the keys were made. One that lay there before is a file no key ever names, such as
    /// one of a typeRoots directory.
    fn unnamed(&self, reads: &Reads, since: f64) -> BTreeMap<String, String> {
        reads
            .texts()
            .into_iter()
            .filter(|(path, _)| {
                !self.named.contains_key(path)
                    && !reads.in_node_modules(path)
                    && touched_since(path, &self.wp.root, since)
            })
            .collect()
    }
}

/// Names the text of a file in a key. One named with two texts is of no version of the workspace.
fn name_text(named: &mut BTreeMap<String, String>, path: String, hash: &str) {
    named
        .entry(path)
        .and_modify(|h| {
            if h != hash {
                *h = reads::CHANGED.to_string();
            }
        })
        .or_insert_with(|| hash.to_string());
}

/// What decides whether a file's facts are current: the import graph with the hashes it is keyed by.
struct KeyGraph {
    salt: String,
    /// Content hash of every node: the files, what they import besides them (see extract::modules), and the package
    /// group nodes (see merkle::is_group_node).
    nodes: BTreeMap<String, String>,
    /// What other files see of each node: its interface hash, or its content hash for files that show all of it.
    interface: BTreeMap<String, String>,
    succ: HashMap<String, Vec<String>>,
    /// The facts key each file's stored or just extracted facts were made under.
    produced: HashMap<String, String>,
}

impl KeyGraph {
    fn hashes(&self) -> Hashes {
        merkle_hashes(
            &self.nodes,
            &self.interface,
            |n| self.succ[n].clone(),
            &self.salt,
        )
    }

    /// The files not yet extracted whose facts were made under another key than the one their file and the
    /// interfaces it imports give now, sorted.
    fn pending(
        &self,
        keys: &HashMap<String, String>,
        files: &[String],
        extracted: &BTreeSet<String>,
    ) -> Vec<String> {
        files
            .iter()
            .filter(|f| {
                !extracted.contains(*f)
                    && self.produced.get(*f).map(String::as_str) != Some(&keys[*f])
            })
            .cloned()
            .collect()
    }
}

struct Stored {
    merkle: HashMap<String, String>,
    content_hashes: HashMap<String, String>,
    stats: HashMap<String, FileStat>,
}

/// The frontend of each project of a plan, in their order. They hold the compiler's data, so they are kept apart from
/// the plan, which outlives them.
type PlanFrontends<'a> = Vec<Box<dyn ProjectFrontend + 'a>>;

struct Plan<'a> {
    /// When it was begun, in ms.
    started: f64,
    projects: Vec<ProjectPlan<'a>>,
    removed: Vec<String>,
    stored: HashMap<String, FileStat>,
    /// The stored content hash of every file, and whether that text holds a secret.
    rows: HashMap<String, (String, bool)>,
    others: Others,
}

/// The files that may declare secrets and are not indexed, against what the store holds of them: those check scans, and
/// the env files that are not listed.
#[derive(Default)]
struct Others {
    /// Those read for this plan, as they are now: new, changed, edited just before they were last read, or readable
    /// again.
    read: Vec<OtherFile>,
    /// Those known to hold a value that is concealed in every file.
    holding: Vec<OtherFile>,
    gone: Vec<String>,
    /// What those read hold.
    learnt: Learnt,
    /// Whether the store has to learn of it. One that is only read again, as it was edited just now, is not written.
    dirty: bool,
    /// Whether one that was read or is gone held such a value.
    held: bool,
    /// Whether one that could not be read at the last run can be now: what was stored meanwhile may hold its values.
    seen_again: bool,
    /// Whether one that held such a value cannot be read: what is concealed may be a value of it, so it stays.
    blind: bool,
}

impl Others {
    fn of(ws: &Workspace, store: &Store, files: Vec<&String>) -> Result<Others, String> {
        let rows = store.list_other_files().map_err(se)?;
        // under another policy each may hold other secrets
        let same = store.meta("concealing").map_err(se)?.as_deref() == Some(policy(ws).as_str());
        let mut stored: HashMap<String, OtherFile> =
            rows.into_iter().map(|f| (f.path.clone(), f)).collect();
        let mut out = Others::default();
        let mut before = Vec::new();
        for path in files {
            let checked_ms = now_ms();
            let abs = ws.abs_path(path)?;
            let mut now = OtherFile {
                path: path.clone(),
                size: 0.0,
                mtime_ms: 0.0,
                ctime_ms: 0.0,
                ino: 0,
                checked_ms,
                secrets: false,
                unread: false,
            };
            match std::fs::metadata(&abs) {
                Ok(st) if !st.is_file() => continue,
                Ok(st) => {
                    now.size = st.len() as f64;
                    now.mtime_ms = fsx::mtime_ms(&st);
                    now.ctime_ms = fsx::ctime_ms(&st);
                    now.ino = std::os::unix::fs::MetadataExt::ino(&st) as i64;
                }
                // deleted, or a link to nothing
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {}
            }
            let prev = stored.remove(path);
            let settled = same
                && prev.as_ref().is_some_and(|p| {
                    p.size == now.size
                        && p.mtime_ms == now.mtime_ms
                        && p.ctime_ms == now.ctime_ms
                        && p.ino == now.ino
                        && p.mtime_ms + RACY_MS <= p.checked_ms
                });
            if let Some(p) = prev.as_ref().filter(|p| settled && !p.unread) {
                if p.secrets {
                    out.holding.push(p.clone());
                }
                continue;
            }
            out.read.push(now);
            before.push((prev, settled));
        }
        let paths: Vec<&str> = out.read.iter().map(|f| f.path.as_str()).collect();
        let found = out.learnt.read_others(ws, &paths)?;
        for ((now, (prev, settled)), secrets) in out.read.iter_mut().zip(before).zip(found) {
            let (held, unread) = prev.map_or((false, false), |p| (p.secrets, p.unread));
            now.unread = secrets.is_none();
            now.secrets = secrets.unwrap_or(held);
            out.blind |= now.unread && held;
            out.held |= held && !now.unread;
            out.seen_again |= unread && !now.unread;
            // one that still cannot be read is as it was noted
            out.dirty |= !(settled && now.unread)
                && (now.secrets
                    || held
                    || now.unread != unread
                    || now.mtime_ms + RACY_MS <= now.checked_ms);
        }
        for (path, f) in stored {
            out.held |= f.secrets;
            out.dirty |= f.secrets || f.unread;
            out.gone.push(path);
        }
        Ok(out)
    }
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

/// Input outside the import graph that changes extraction results for every file of a project. The texts it names are
/// added to named.
fn global_salt(
    wp: &WorkspaceProject,
    frontend: &dyn ProjectFrontend,
    named: &mut BTreeMap<String, String>,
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
    for f in frontend
        .ambient_files()
        .into_iter()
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
    let manifests_outside = manifests
        .root_manifests(&wp.prefix)?
        .into_iter()
        .filter(|abs| ws.from_absolute(abs).is_none());
    for abs in manifests_outside.chain(frontend.outer_files()) {
        let hash = sha256(&fsx::read_utf8(Path::new(&abs))?);
        outer.push(format!(
            "[{},{}]",
            js::quote(&npath::relative(&ws.root, &abs)),
            js::quote(&hash)
        ));
        name_text(named, abs, &hash);
    }
    // whether a config lists a declaration file is read from the disk, not from the listing
    let loose = frontend.loose_files();
    if !loose.is_empty() {
        outer.push(json_strings(&loose));
    }
    let mut hashed = Vec::new();
    for f in &inputs {
        let abs = wp.abs_path(&f[wp.prefix.len()..]);
        let hash = sha256(&fsx::read_utf8(Path::new(&abs))?);
        hashed.push(format!("[{},{}]", js::quote(f), js::quote(&hash)));
        name_text(named, abs, &hash);
    }
    // LSP server identities are folded per language into each file's key node so changing one language's
    // server binary only invalidates files of that language, while keeping the empty slot in the global salt
    // format identical to the LSP-off baseline.
    let json = format!(
        "[[{}],{SCHEMA_VERSION},{EXTRACTOR_VERSION},{},{},{},{},{},{},{},[{}]]",
        outer.join(","),
        js::quote(TS_VERSION),
        js::quote(GRAMMAR_VERSION),
        js::quote(&policy(ws)),
        ws.config.get("effects").to_json(),
        ws.config.get("entryPoints").to_json(),
        ws.config.get("exoticRequireStrings").to_json(),
        js::quote(""),
        hashed.join(",")
    );
    Ok(sha256(&json))
}

fn plan_project<'a>(
    ws: &'a Workspace,
    wp: &'a WorkspaceProject,
    fe: &'a dyn Frontends,
    stored: &Stored,
) -> Result<(ProjectPlan<'a>, Box<dyn ProjectFrontend + 'a>), String> {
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
    let mut named = BTreeMap::new();
    let salt = global_salt(wp, &*frontend, &mut named, &all, ws, &manifests)?;
    let deps_key = sha256(&format!(
        "[{},{},{}]",
        js::quote(&salt),
        json_strings(&all),
        json_strings(&files)
    ));
    let listed: HashSet<&str> = all.iter().map(String::as_str).collect();
    let mut content_hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut imports: HashMap<String, Vec<String>> = HashMap::new();
    let mut stats = Vec::new();
    let mut read = Vec::new();
    for file in &files {
        let checked_ms = now_ms();
        let abs = wp.abs_path(&file[wp.prefix.len()..]);
        let st = fsx::stat(Path::new(&abs))?;
        let (size, mtime_ms, ctime_ms) = (st.len() as f64, fsx::mtime_ms(&st), fsx::ctime_ms(&st));
        let ino = std::os::unix::fs::MetadataExt::ino(&st) as i64;
        let prev = stored.stats.get(file);
        let prev_hash = stored.content_hashes.get(file);
        let trusted = match (prev, prev_hash) {
            (Some(p), Some(_)) => {
                p.size == size
                    && p.mtime_ms == mtime_ms
                    && p.ctime_ms == ctime_ms
                    && p.ino == ino
                    && mtime_ms + RACY_MS <= p.checked_ms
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
            Some(p)
                if Some(&hash) == prev_hash
                    && p.deps_key == deps_key
                    && !p.deps.iter().any(|d| modules::resolves_anew(d, &listed)) =>
            {
                p.deps.clone()
            }
            _ if lang::is_typescript_family(Some(l)) || lang::is_syntax_language(Some(l)) => {
                if text.is_none() && lang::is_typescript_family(Some(l)) {
                    text = Some(fsx::read_utf8(Path::new(&abs))?);
                }
                frontend.imported_files(file, l, &mut text)?
            }
            _ => Vec::new(),
        };
        name_text(&mut named, abs, &hash);
        content_hashes.insert(file.clone(), hash);
        imports.insert(file.clone(), deps.clone());
        stats.push(FileStat {
            path: file.clone(),
            size,
            mtime_ms,
            ctime_ms,
            ino,
            checked_ms: if trusted {
                prev.unwrap().checked_ms
            } else {
                checked_ms
            },
            deps_key: deps_key.clone(),
            deps,
            interface_hash: String::new(),
            facts_key: String::new(),
        });
    }
    // package siblings are derived per file while numbering: stored, they are quadratic in the files of one package
    let mut groups: HashMap<String, PackageGroup> = HashMap::new();
    let mut file_edges: HashMap<&str, Vec<String>> = HashMap::new();
    for file in &files {
        let mut edges = imports[file].clone();
        if lang::is_syntax_language(Some(languages[file])) {
            for g in layout.groups(file, languages[file]) {
                edges.push(g.node.clone());
                groups.insert(g.node.clone(), g);
            }
        }
        file_edges.insert(file, edges);
    }
    let mut lsp_salts: HashMap<Lang, String> = HashMap::new();
    let lsp_cfg = ws.config.get("lsp");
    for &lang in languages.values() {
        if !lsp_salts.contains_key(lang) {
            lsp_salts.insert(lang, lsp::lsp_salt_for_language(lsp_cfg, lang)?);
        }
    }
    let mut nodes: BTreeMap<String, String> = content_hashes
        .iter()
        .map(|(file, hash)| {
            let lang_salt = lsp_salts
                .get(languages[file])
                .map(String::as_str)
                .unwrap_or_default();
            let node_hash = if lang_salt.is_empty() {
                hash.clone()
            } else {
                sha256(&format!("{hash}\0{lang_salt}"))
            };
            (file.clone(), node_hash)
        })
        .collect();
    // a file other files see all of: its content; one whose interface was extracted keeps the stored one until it is
    // extracted again (a changed file is extracted in the first round whatever the interface was)
    let mut interface: BTreeMap<String, String> = content_hashes.clone();
    let mut produced: HashMap<String, String> = HashMap::new();
    for s in &stats {
        let Some(p) = stored.stats.get(&s.path) else {
            continue;
        };
        if languages[&s.path] == "typescript" || lang::is_syntax_language(Some(languages[&s.path]))
        {
            interface.insert(s.path.clone(), p.interface_hash.clone());
        }
        produced.insert(s.path.clone(), p.facts_key.clone());
    }
    for node in groups.keys() {
        nodes.insert(node.clone(), String::new());
        interface.insert(node.clone(), String::new());
    }
    // an import that leads out of the project files: the text it leads to, which the key names only in a digest
    // with others, as a file git ignores may hold a secret
    let outside: BTreeSet<&String> = imports
        .values()
        .flatten()
        .filter(|d| modules::outside_file(d).is_some() || modules::is_unresolved_import(d))
        .collect();
    for &d in &outside {
        let mut hash = String::new();
        if let Some(f) = modules::outside_file(d) {
            let abs = outside_path(&wp.root, &wp.prefix, f);
            if let Ok(text) = fsx::read_utf8(Path::new(&abs)) {
                hash = sha256(&text);
            }
            name_text(&mut named, abs, &hash);
        }
        nodes.insert(d.clone(), hash.clone());
        interface.insert(d.clone(), hash);
    }
    let mut succ: HashMap<String, Vec<String>> = file_edges
        .into_iter()
        .map(|(f, e)| (f.to_string(), e))
        .collect();
    for (node, g) in &groups {
        succ.insert(node.clone(), layout.group_members(g));
    }
    succ.extend(outside.into_iter().map(|d| (d.clone(), Vec::new())));
    let keys = KeyGraph {
        salt,
        nodes,
        interface,
        succ,
        produced,
    };
    let Hashes {
        mut merkle,
        facts_key,
    } = keys.hashes();
    merkle.retain(|n, _| languages.contains_key(n));
    let changed = keys.pending(&facts_key, &files, &BTreeSet::new());
    let moved: Vec<String> = files
        .iter()
        .filter(|f| stored.merkle.get(*f) != merkle.get(*f))
        .cloned()
        .collect();
    let plan = ProjectPlan {
        wp,
        files,
        discovered: all,
        languages,
        merkle,
        content_hashes: content_hashes.into_iter().collect(),
        changed,
        extracted: BTreeSet::new(),
        moved,
        stats,
        read,
        keys,
        named,
        facts_key,
    };
    Ok((plan, frontend))
}

fn plan<'a>(
    ws: &'a Workspace,
    store: &Store,
    fe: &'a dyn Frontends,
) -> Result<(Plan<'a>, PlanFrontends<'a>), String> {
    let started = now_ms();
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
    let (mut projects, mut frontends) = (Vec::new(), Vec::new());
    for p in &ws.projects {
        let (project, frontend) = plan_project(ws, p, fe, &stored)?;
        projects.push(project);
        frontends.push(frontend);
    }
    let current: HashSet<&String> = projects.iter().flat_map(|p| &p.files).collect();
    let mut removed: Vec<String> = rows
        .iter()
        .map(|f| f.path.clone())
        .filter(|f| !current.contains(f))
        .collect();
    js::sort_strings(&mut removed);
    let discovered: Vec<String> = projects.iter().flat_map(|p| p.discovered.clone()).collect();
    let env = unlisted_env_files(ws)?;
    let mut others = not_indexed(&discovered, |f| current.contains(&f.to_string()));
    others.extend(&env);
    let others = Others::of(ws, store, others)?;
    let plan = Plan {
        started,
        projects,
        removed,
        stored: stored.stats,
        rows: rows
            .into_iter()
            .map(|f| (f.path, (f.content_hash, f.secrets)))
            .collect(),
        others,
    };
    Ok((plan, frontends))
}

/// Whether the stored stat a serves as well as b, the one of this run. When only the time of reading moved, b is worth a
/// write once the file is old enough to be trusted by it; until then the file is read again after either.
fn same_stat(a: &FileStat, b: &FileStat) -> bool {
    a.size == b.size
        && a.mtime_ms == b.mtime_ms
        && a.ctime_ms == b.ctime_ms
        && a.ino == b.ino
        && (a.checked_ms == b.checked_ms || b.mtime_ms + RACY_MS > b.checked_ms)
        && a.deps_key == b.deps_key
        && a.deps == b.deps
        && a.interface_hash == b.interface_hash
        && a.facts_key == b.facts_key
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

/// Replaces uncertain scope call edges of the re-extracted files by language-server answers.
fn with_lsp(
    ws: &Workspace,
    store: &Store,
    fe: &dyn Frontends,
    pp: &ProjectPlan,
    round: &[String],
    facts: &mut HashMap<String, FileFacts>,
) -> Result<LspOutcome, String> {
    let sites: Vec<lsp::LspSite> = round
        .iter()
        .flat_map(|f| facts[f].lsp_sites.clone())
        .collect();
    if sites.is_empty() {
        return Ok(LspOutcome {
            edges: Vec::new(),
            superseded: HashSet::new(),
            caveats: Vec::new(),
            requests: 0,
            changed: Vec::new(),
        });
    }
    let ctx = LspContext {
        facts,
        content_hashes: &pp.content_hashes,
        languages: &pp.languages,
    };
    let result = fe.resolve_lsp(ws, store, pp.wp, &ctx, &sites)?;
    for file in round {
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
    Ok(result)
}

/// Facts extracted for one file, with the doc comments computed from the exact planned text, ready to commit.
struct StagedFile {
    file: String,
    project: String,
    language: String,
    content_hash: String,
    merkle_hash: String,
    secrets: bool,
    concealed: bool,
    facts: FileFacts,
    docs: Vec<String>,
}

/// What extracting a round produced outside the write transaction.
struct Round {
    /// What other files see of each file: its interface hash, None when they see all of it.
    shown: HashMap<String, Option<String>>,
    staged: Vec<StagedFile>,
    caveats: Vec<String>,
    requests: i64,
    /// A file whose text changed since the plan read it: what the round built is not of one version of the workspace.
    changed: Option<String>,
}

/// Extracts the files of a round (and resolves language-server call sites when enabled) without holding a write
/// transaction. Validates source_hash and reads doc comments against the planned content hash, stopping at the first
/// file whose text is no longer the one the plan hashed.
fn extract_round(
    ws: &Workspace,
    store: &Store,
    fe: &dyn Frontends,
    pp: &ProjectPlan,
    frontend: &mut dyn ProjectFrontend,
    round: &[String],
    lsp_enabled: bool,
    learnt: &Learnt,
) -> Result<Round, String> {
    let languages = pp.languages.clone();
    let view = PlanView {
        wp: pp.wp,
        languages: &languages,
        content_hashes: &pp.content_hashes,
        merkle: &pp.merkle,
        learnt,
    };
    let mut shown: HashMap<String, Option<String>> = HashMap::new();
    let mut staged: Vec<StagedFile> = Vec::new();
    let mut changed: Option<String> = None;
    if !lsp_enabled {
        let extracted = frontend.extract(round, &languages, &mut |file, ff| {
            shown.insert(file.to_string(), ff.interface_hash.clone());
            match view.stage(file, ff)? {
                Some(s) => {
                    staged.push(s);
                    Ok(())
                }
                None => {
                    changed = Some(file.to_string());
                    Err(format!("{file} changed while it was indexed"))
                }
            }
        });
        if changed.is_none() {
            extracted?;
        }
        return Ok(Round {
            shown,
            staged,
            caveats: Vec::new(),
            requests: 0,
            changed,
        });
    }
    let mut facts: HashMap<String, FileFacts> = HashMap::new();
    frontend.extract(round, &languages, &mut |file, ff| {
        facts.insert(file.to_string(), ff);
        Ok(())
    })?;
    let outcome = with_lsp(ws, store, fe, pp, round, &mut facts)?;
    changed = outcome.changed.into_iter().next();
    for file in round {
        if changed.is_some() {
            break;
        }
        let ff = facts.remove(file).unwrap();
        shown.insert(file.clone(), ff.interface_hash.clone());
        match view.stage(file, ff)? {
            Some(s) => staged.push(s),
            None => changed = Some(file.clone()),
        }
    }
    Ok(Round {
        shown,
        staged,
        caveats: outcome.caveats,
        requests: outcome.requests,
        changed,
    })
}

/// How many times a plan is made again because another connection committed to the index file, or a file it planned
/// to extract changed, before this one could write.
const PLAN_ATTEMPTS: usize = 8;

/// The file stats a run has to write: every extracted file's and those whose stat moved, with the interface hash and
/// facts key the plan's key graph gives now.
fn stats_to_write(p: &mut Plan) -> Vec<FileStat> {
    let mut out = Vec::new();
    for pp in &mut p.projects {
        for s in &mut pp.stats {
            s.interface_hash = pp.keys.interface[&s.path].clone();
            s.facts_key = pp.facts_key[&s.path].clone();
            let prev = p.stored.get(&s.path);
            if pp.extracted.contains(&s.path) || prev.is_none_or(|prev| !same_stat(prev, s)) {
                out.push(s.clone());
            }
        }
    }
    out
}

fn discovered_files(p: &Plan) -> Vec<String> {
    let mut discovered: Vec<String> = p
        .projects
        .iter()
        .flat_map(|pp| pp.discovered.iter().cloned())
        .collect();
    js::sort_strings(&mut discovered);
    discovered
}

fn report_of(
    ws: &Workspace,
    store: &Store,
    p: &Plan,
    link_count: usize,
    warnings: Vec<String>,
    relinked: bool,
    generation: u64,
    mut caveats: Vec<String>,
    lsp_requests: i64,
) -> Result<IndexReport, String> {
    caveats.extend(unread(ws, &store.list_other_files().map_err(se)?));
    let counts: HashMap<&str, i64> = store.counts().map_err(se)?.into_iter().collect();
    let mut read: Vec<String> = p
        .projects
        .iter()
        .flat_map(|pp| pp.read.iter().cloned())
        .collect();
    js::sort_strings(&mut read);
    let mut reextracted: Vec<String> = p
        .projects
        .iter()
        .flat_map(|pp| pp.extracted.iter().cloned())
        .collect();
    js::sort_strings(&mut reextracted);
    Ok(IndexReport {
        scanned: p.projects.iter().map(|pp| pp.files.len()).sum(),
        reextracted,
        removed: p.removed.clone(),
        symbols: counts["symbols"],
        edges: counts["edges"],
        effects: counts["effects"],
        entry_points: store.list_entry_points().map_err(se)?.len() as i64,
        services: counts["services"],
        routes: counts["routes"],
        links: link_count,
        relinked,
        generation,
        warnings,
        caveats,
        lsp_requests,
        read,
    })
}

fn stored_link_count(store: &Store) -> Result<usize, StoreError> {
    let n: i64 = store.db.query_row(
        "SELECT count(*) FROM edges WHERE kind IN ('calls-route', 'publishes-to', 'uses-table')",
        [],
        |r| r.get(0),
    )?;
    Ok(n as usize)
}

fn stored_link_warnings(store: &Store) -> Result<Option<Vec<String>>, StoreError> {
    let Some(raw) = store.meta("links_warnings")? else {
        return Ok(None);
    };
    let Ok(Value::Array(items)) = js::parse_json(&raw) else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Value::String(s) = item else {
            return Ok(None);
        };
        out.push(s);
    }
    Ok(Some(out))
}

fn encode_warnings(warnings: &[String]) -> String {
    Value::Array(warnings.iter().cloned().map(Value::String).collect()).to_json()
}

fn generation_of(store: &Store) -> Result<u64, StoreError> {
    Ok(store
        .meta("generation")?
        .and_then(|g| g.parse().ok())
        .unwrap_or(0))
}

/// What a plan found against the stored index.
enum Planned<'a> {
    /// Nothing differs: the report of the index as it is, with no write.
    Clean(IndexReport),
    /// Something differs, planned against this version of the index file.
    Dirty(Plan<'a>, PlanFrontends<'a>, i64),
}

/// Plans in one read snapshot, so every fact the plan compares is of one version of the index file, and finds out
/// whether anything differs: files, the project set, removals, stat caches and the links built from the stored facts
/// and the workspace's catalog and API documents. A clean workspace takes no write transaction.
fn plan_changes<'a>(
    ws: &'a Workspace,
    store: &Store,
    fe: &'a dyn Frontends,
) -> Result<Planned<'a>, String> {
    store
        .transaction(|| -> Result<Planned<'a>, StoreError> {
            let version = store.data_version().map_err(se)?;
            let (mut p, frontends) = plan(ws, store, fe)?;
            let dirty = p
                .projects
                .iter()
                .any(|pp| !pp.changed.is_empty() || !pp.moved.is_empty())
                || !p.removed.is_empty()
                || p.others.dirty
                || !same_projects(ws, store)?
                || store.meta("concealing")?.as_deref() != Some(policy(ws).as_str())
                || !stats_to_write(&mut p).is_empty();
            if dirty {
                return Ok(Planned::Dirty(p, frontends, version));
            }
            let discovered = discovered_files(&p);
            let inputs_key = links_inputs_key(ws, &discovered)?;
            let cached_clean = store.meta("links").map_err(se)?.is_some()
                && store.meta("links_inputs").map_err(se)?.as_deref() == Some(inputs_key.as_str());
            let (link_count, warnings) =
                if cached_clean && let Some(warnings) = stored_link_warnings(store)? {
                    (stored_link_count(store)?, warnings)
                } else {
                    let concealer = Concealer::over(ws, store).map_err(|e| e.to_string())?;
                    let links = build_links(ws, store, &discovered, &concealer)?;
                    if store.meta("links").map_err(se)?.as_deref() != Some(links.key().as_str()) {
                        return Ok(Planned::Dirty(p, frontends, version));
                    }
                    (links.edges.len(), links.warnings)
                };
            let mut caveats = Vec::new();
            for pp in &p.projects {
                caveats.extend(lang::compile_db::load(&pp.wp.root, &pp.wp.prefix).caveats);
            }
            let generation = generation_of(store)?;
            Ok(Planned::Clean(report_of(
                ws, store, &p, link_count, warnings, false, generation, caveats, 0,
            )?))
        })
        .map_err(se)
}

/// The report of the index as it is when it already equals the workspace, from the snapshot the store is in (the
/// caller's transaction); None when something differs. Writes nothing and takes no write lock, so a connection that
/// may only read (or is behind a long writer) can tell whether it may answer from its snapshot.
pub fn read_current(
    ws: &Workspace,
    store: &Store,
    fe: &dyn Frontends,
) -> Result<Option<IndexReport>, String> {
    Ok(match plan_changes(ws, store, fe) {
        Ok(Planned::Clean(report)) => Some(report),
        Ok(Planned::Dirty(..)) => None,
        // a listed file went away: something differs
        Err(e) if fsx::is_gone(&e) => None,
        Err(e) => return Err(e),
    })
}

/// Incremental, idempotent index of every project of the workspace: a failure keeps the previous index. A file is
/// extracted when its content changed or the interface of anything it imports did (its facts key moved);
/// extracting a file whose interface changed moves the keys of its importers, so extraction runs in rounds until no
/// file is pending. Every file's Merkle hash is rewritten, as the check caches key on it.
///
/// The plan is made in a read snapshot and only a plan that found a difference takes the write lock, in one
/// transaction that starts by checking that no other connection committed since the plan (else it is made again).
///
/// It is made again, too, when a file it lists is gone, and when what was read is not what its keys name: facts of other
/// texts under those keys would be taken for current by every later run.
pub fn index_workspace(
    ws: &Workspace,
    store: &Store,
    fe: &dyn Frontends,
) -> Result<IndexReport, String> {
    // what an earlier run had to leave
    store.remove_old_pages();
    let mut gone = None;
    let mut unnamed = Unnamed::new();
    for attempt in 1..=PLAN_ATTEMPTS {
        let done = plan_changes(ws, store, fe).and_then(|planned| match planned {
            Planned::Clean(report) => {
                look_at_revisions(ws, store, None)?;
                Ok(Some(report))
            }
            Planned::Dirty(p, frontends, version) => {
                write_plan(ws, store, fe, p, frontends, version, &mut unnamed)
            }
        });
        match done {
            Ok(Some(report)) => return Ok(report),
            Ok(None) => {}
            // the next listing is without it; the same again is no file that just went away
            Err(e) if fsx::is_gone(&e) && attempt < PLAN_ATTEMPTS && gone.as_ref() != Some(&e) => {
                gone = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(format!(
        "the index or its files changed under {PLAN_ATTEMPTS} plans in a row: other processes are writing them; run this again"
    ))
}

/// What a run knows of the secrets of the files it plans.
struct Secrets {
    learnt: Learnt,
    /// Whether the index was made under the same policy. Else every file is extracted.
    same: bool,
    /// Values of the files whose text changed that a stored fact or result may hold from when they were none.
    fresh: Vec<String>,
    /// Whether a file that held a secret has another text or is gone: what was concealed may be none by now.
    lost: bool,
    /// Files to extract again though nothing they depend on changed: they hold a fresh value, or a value was concealed
    /// in them that may be none. Found once per plan.
    again: BTreeSet<String>,
    /// See conceal::digest.
    digest: String,
}

impl Secrets {
    /// Reads the files whose text is new and those that hold a secret; None when one no longer has the planned text.
    fn of_plan(ws: &Workspace, store: &Store, p: &mut Plan) -> Result<Option<Secrets>, String> {
        let same = store.meta("concealing").map_err(se)?.as_deref() == Some(policy(ws).as_str());
        let of = || p.projects.iter().flat_map(|pp| &pp.content_hashes);
        let edited = |f: &str, hash: &str| p.rows.get(f).is_none_or(|(h, _)| h != hash);
        let read: Vec<(String, String)> = of()
            .filter(|(f, hash)| !same || edited(f, hash) || p.rows[*f].1)
            .map(|(f, hash)| (f.clone(), hash.clone()))
            .collect();
        let Some(mut learnt) = Learnt::read(ws, &read)? else {
            return Ok(None);
        };
        let holding: Vec<&str> = p.others.holding.iter().map(|f| f.path.as_str()).collect();
        let found = learnt.read_others(ws, &holding)?;
        if found.iter().any(|s| *s != Some(true)) {
            // changed since the plan
            return Ok(None);
        }
        learnt.extend(std::mem::take(&mut p.others.learnt));
        let now: HashMap<&String, &String> = of().collect();
        // the same values as at the last run: a file was only read again
        let digest = learnt.digest(ws);
        let known = !p.others.seen_again
            && store.meta("secrets").map_err(se)?.as_deref() == Some(digest.as_str());
        let lost = !known
            && !p.others.blind
            && (p.others.held
                || p.rows
                    .iter()
                    .any(|(f, (hash, secrets))| *secrets && now.get(f) != Some(&hash)));
        let mut fresh = Vec::new();
        if !p.rows.is_empty() && !known {
            let names = Concealer::over(ws, store)?;
            let texts = read.iter().filter(|(f, hash)| !same || edited(f, hash));
            let changed = texts
                .map(|(f, _)| f)
                .chain(p.others.read.iter().map(|f| &f.path));
            let mut seen = HashSet::new();
            for v in changed.flat_map(|f| learnt.values(f)) {
                if seen.insert(v) && !names.is_name(v)? {
                    fresh.push(v.clone());
                }
            }
        }
        let again = if same {
            store.files_holding(&fresh, lost).map_err(se)?
        } else {
            BTreeSet::new()
        };
        Ok(Some(Secrets {
            learnt,
            same,
            fresh,
            lost,
            again,
            digest,
        }))
    }
}

/// Conceals what was extracted, once every name it holds is known.
fn conceal_staged<'a>(
    ws: &'a Workspace,
    store: &'a Store,
    p: &Plan,
    learnt: Learnt,
    staged: &mut [StagedFile],
) -> Result<Concealer<'a>, String> {
    let files = p.projects.iter().flat_map(|pp| &pp.files);
    let mut c = Concealer::storing(ws, store, files, learnt)?;
    for s in staged.iter().flat_map(|f| &f.facts.symbols) {
        c.names.insert(s.name.clone());
        if let Some((_, qualified)) = s.id.split_once('#') {
            c.names.insert(qualified.to_string());
        }
    }
    // most texts are few and stand in many files
    let mut seen: HashMap<String, Option<String>> = HashMap::new();
    for f in staged {
        conceal_facts(&c, f, &mut seen)?;
    }
    Ok(c)
}

fn conceal_facts(
    c: &Concealer,
    f: &mut StagedFile,
    seen: &mut HashMap<String, Option<String>>,
) -> Result<(), String> {
    let own = Files::from([f.file.clone()]);
    let mut concealed = false;
    let mut hide = |s: &mut String| -> Result<bool, String> {
        if s.is_empty() {
            return Ok(false);
        }
        let shown = if f.secrets {
            Some(c.text(s, &own)?).filter(|t| t != s)
        } else if let Some(t) = seen.get(s) {
            t.clone()
        } else {
            let t = Some(c.text(s, &own)?).filter(|t| t != s);
            seen.insert(s.clone(), t.clone());
            t
        };
        let hidden = shown.is_some();
        concealed |= hidden;
        if let Some(t) = shown {
            *s = t;
        }
        Ok(hidden)
    };
    for s in &mut f.facts.symbols {
        let mark = SymbolFact::signature_mark(&s.signature);
        if hide(&mut s.signature)? {
            s.concealed = mark;
        }
        for d in &mut s.decorators {
            hide(d)?;
        }
    }
    for d in &mut f.docs {
        hide(d)?;
    }
    for e in &mut f.facts.edges {
        if e.to_id.starts_with("ext:") || e.to_id.starts_with("unresolved:") {
            hide(&mut e.to_id)?;
        }
        hide(&mut e.provenance.detail)?;
    }
    for r in &mut f.facts.refs {
        hide(&mut r.provenance.detail)?;
    }
    for e in &mut f.facts.effects {
        for s in [&mut e.target, &mut e.operation, &mut e.provenance.detail]
            .into_iter()
            .chain(&mut e.columns)
        {
            hide(s)?;
        }
    }
    for e in &mut f.facts.entry_points {
        hide(&mut e.detail)?;
        hide(&mut e.provenance.detail)?;
    }
    f.concealed = concealed;
    Ok(())
}

/// Removes the revision indexes beside the live index that were made for other secrets than it conceals, if that is not
/// yet noted as done since the secrets last changed. It runs after the commit that raised the count of changes, so a
/// build that asked the live index for its secrets before is seen here: the note then lacks, and the next run looks
/// again. c is what this run conceals, when it knows.
fn look_at_revisions(ws: &Workspace, store: &Store, c: Option<&Concealer>) -> Result<(), String> {
    let Some(changes) = store.meta("secret_changes").map_err(se)? else {
        return Ok(());
    };
    if store.meta("revisions").map_err(se)?.as_ref() == Some(&changes) {
        return Ok(());
    }
    let live = store.db.path().map(Path::new);
    let Some(dir) = live
        .filter(|p| p.file_name().is_some_and(|n| n == "skim.db"))
        .and_then(Path::parent)
    else {
        return Ok(());
    };
    let digest = match c {
        Some(c) => c.digest()?,
        None => Concealer::over(ws, store)?.digest()?,
    };
    if remove_revisions(dir, &digest) {
        store.note_done("revisions", &changes);
    }
    Ok(())
}

/// The listing of each project under the last plan and the files read then that ProjectPlan::unnamed tells.
type Unnamed = HashMap<String, (Vec<String>, BTreeMap<String, String>)>;

/// Writes a plan made at the given version of the index file; None when another connection committed since, or when
/// a file that was read no longer has the text the plan hashed (nothing is written: the facts, docs and content hash
/// of a file are of one version of it, and its facts are of the texts its key names). Files read that no key names
/// make it None once: when the next plan has the same listing and reads the same ones, they are such as no key names.
///
/// Extraction (TS compiler, tree-sitter, LSP IPC) and doc-comment parsing run outside the SQLite write lock so
/// concurrent readers and writers are not blocked on long compiler/LSP work. The write transaction (BEGIN IMMEDIATE)
/// starts only once all facts are staged, checks data_version against the plan's snapshot, and commits the staged
/// facts, links and symbol ranks atomically. Each frontend is dropped after the last round of its project, so the
/// compiler's data of one project is not held while the next is extracted or the facts are written.
fn write_plan(
    ws: &Workspace,
    store: &Store,
    fe: &dyn Frontends,
    mut p: Plan,
    frontends: PlanFrontends,
    version: i64,
    unnamed: &mut Unnamed,
) -> Result<Option<IndexReport>, String> {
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
    // Quick check before running expensive extraction: if another connection already committed since the plan's
    // snapshot, retry with a fresh plan instead of wasting compiler/LSP work.
    if store.data_version().map_err(se)? != version {
        return Ok(None);
    }
    let Some(secrets) = Secrets::of_plan(ws, store, &mut p)? else {
        return Ok(None);
    };
    for pp in &mut p.projects {
        let more = pp.files.iter().filter(|f| secrets.again.contains(*f));
        let round: BTreeSet<String> = pp.changed.iter().chain(more).cloned().collect();
        pp.changed = round.into_iter().collect();
        js::sort_strings(&mut pp.changed);
    }
    let mut staged_files: Vec<StagedFile> = Vec::new();
    let mut settled = true;
    for (pp, mut frontend) in p.projects.iter_mut().zip(frontends) {
        loop {
            let round = std::mem::take(&mut pp.changed);
            if round.is_empty() {
                break;
            }
            let r = extract_round(
                ws,
                store,
                fe,
                pp,
                &mut *frontend,
                &round,
                lsp_enabled,
                &secrets.learnt,
            );
            if r.is_err() && frontend.reads().is_some_and(|r| r.differ(&pp.named)) {
                return Ok(None);
            }
            let r = r?;
            if r.changed.is_some() {
                return Ok(None);
            }
            caveats.extend(r.caveats);
            lsp_requests += r.requests;
            staged_files.extend(r.staged);
            for file in round {
                let seen = match r.shown.get(&file) {
                    Some(Some(h)) => h.clone(),
                    _ => pp.content_hashes[&file].clone(),
                };
                pp.keys.interface.insert(file.clone(), seen);
                pp.extracted.insert(file);
            }
            pp.facts_key = pp.keys.hashes().facts_key;
            pp.changed = pp.keys.pending(&pp.facts_key, &pp.files, &pp.extracted);
        }
        if let Some(reads) = frontend.reads() {
            if reads.differ(&pp.named) {
                return Ok(None);
            }
            let found = pp.unnamed(reads, p.started - RACY_MS);
            if !found.is_empty() {
                let now = (pp.discovered.clone(), found);
                settled &= unnamed.get(&pp.wp.name) == Some(&now);
                unnamed.insert(pp.wp.name.clone(), now);
            }
        }
    }
    if !settled {
        return Ok(None);
    }
    // the index is of other secrets than before
    let changed = !secrets.same || secrets.lost || !secrets.fresh.is_empty();
    let first = p.rows.is_empty();
    let concealer = conceal_staged(ws, store, &p, secrets.learnt, &mut staged_files)?;
    let stats = stats_to_write(&mut p);
    let discovered = discovered_files(&p);
    let inputs_key = links_inputs_key(ws, &discovered)?;
    let mut links: Option<Links> = None;
    let mut relinked = false;
    let mut generation = 0;
    let mut raced = false;
    let written = store.write_transaction(|| -> Result<(), StoreError> {
        if store.data_version()? != version {
            raced = true;
            return Ok(());
        }
        // edges and entry points may reference symbols of changed files written later
        store.defer_foreign_keys()?;
        for wp in &ws.projects {
            store.upsert_project(&ProjectFact {
                name: wp.name.clone(),
                path: wp.path.clone(),
            })?;
        }
        // all old facts go before any new one is written: deleting a file's symbols takes what other files say of them
        let replaced: Vec<String> = p
            .removed
            .iter()
            .chain(staged_files.iter().map(|s| &s.file))
            .cloned()
            .collect();
        let (entry_points, edges) = store.facts_of_others_on(&replaced)?;
        for file in &replaced {
            store.delete_facts_for_file(file)?;
        }
        let live: HashSet<&str> = ws.projects.iter().map(|wp| wp.name.as_str()).collect();
        for old in store.list_projects()? {
            if !live.contains(old.name.as_str()) {
                store.delete_project(&old.name)?;
            }
        }
        for s in &staged_files {
            write_staged(store, s)?;
        }
        for e in &entry_points {
            if store.get_symbol(&e.symbol_id)?.is_some() {
                store.upsert_entry_point(e)?;
            }
        }
        for e in &edges {
            if store.get_symbol(&e.from_id)?.is_some() {
                store.upsert_edge(e)?;
            }
        }
        for pp in &p.projects {
            // files that kept their facts: the Merkle hash the check caches key on follows what they import
            for file in &pp.moved {
                if !pp.extracted.contains(file) {
                    store.update_merkle_hash(file, &pp.merkle[file])?;
                }
            }
        }
        for s in &stats {
            store.upsert_file_stat(s)?;
        }
        // links span services and re-extracting a file removes the link edges of its symbols: rebuilt from the
        // stored facts whenever anything was written
        let l = build_links(ws, store, &discovered, &concealer)?;
        if links_inputs_key(ws, &discovered)? != inputs_key {
            raced = true;
            return Err(StoreError::Failed("a linked document changed".into()));
        }
        let key = l.key();
        relinked = store.meta("links")?.as_deref() != Some(key.as_str());
        store.replace_links(&l.services, &l.routes, &l.edges)?;
        store.set_meta("links", &key)?;
        store.set_meta("links_inputs", &inputs_key)?;
        store.set_meta("concealing", &policy(ws))?;
        for f in &p.others.read {
            store.upsert_other_file(f)?;
        }
        for f in &p.others.gone {
            store.delete_other_file(f)?;
        }
        store.set_meta("secrets", &secrets.digest)?;
        if changed {
            let n = store.meta("secret_changes")?.and_then(|n| n.parse().ok());
            let n = (n.unwrap_or(0u64) + 1).to_string();
            store.set_meta("secret_changes", &n)?;
        }
        store.forget_results(&secrets.fresh)?;
        if !secrets.same || secrets.lost {
            store.forget_redacted_results()?;
        }
        if !first && (!secrets.same || !secrets.fresh.is_empty()) {
            store.merge_search()?;
            store.note_old_pages()?;
        }
        store.set_meta("links_warnings", &encode_warnings(&l.warnings))?;
        let facts_changed = !p.removed.is_empty()
            || relinked
            || p.projects.iter().any(|pp| !pp.extracted.is_empty());
        generation = generation_of(store)? + u64::from(facts_changed || changed);
        if facts_changed {
            store.rank_symbols()?;
        }
        if facts_changed || changed {
            store.set_meta("generation", &generation.to_string())?;
        }
        links = Some(l);
        Ok(())
    });
    if raced {
        return Ok(None);
    }
    written.map_err(se)?;
    store.remove_old_pages();
    look_at_revisions(ws, store, Some(&concealer))?;
    let links = links.unwrap();
    Ok(Some(report_of(
        ws,
        store,
        &p,
        links.edges.len(),
        links.warnings,
        relinked,
        generation,
        caveats,
        lsp_requests,
    )?))
}

/// The parts of a project plan staging a file's facts needs, borrowed apart from its frontend.
struct PlanView<'a> {
    wp: &'a WorkspaceProject,
    languages: &'a HashMap<String, Lang>,
    content_hashes: &'a HashMap<String, String>,
    merkle: &'a HashMap<String, String>,
    learnt: &'a Learnt,
}

impl PlanView<'_> {
    /// Stages a file's facts with the doc comments of its symbols; None when the text the facts or the docs come from
    /// is not the one the plan hashed.
    fn stage(&self, file: &str, ff: FileFacts) -> Result<Option<StagedFile>, String> {
        let planned = &self.content_hashes[file];
        if ff.source_hash.as_ref().is_some_and(|h| h != planned) {
            return Ok(None);
        }
        // the doc comments the search indexes, from the file as extracted: read again, so of the planned text too
        let text = if ff.symbols.is_empty() {
            String::new()
        } else {
            let text = fsx::read_utf8(Path::new(&self.wp.abs_path(&file[self.wp.prefix.len()..])))?;
            if sha256(&text) != *planned {
                return Ok(None);
            }
            text
        };
        let lines: Vec<&str> = text
            .lines()
            .enumerate()
            .map(|(i, l)| self.learnt.line(file, i + 1, l))
            .collect();
        let docs: Vec<String> = ff
            .symbols
            .iter()
            .map(|s| {
                if s.kind == "module" {
                    String::new()
                } else {
                    doc_comment(
                        &lines,
                        s.range.start_line,
                        s.range.end_line,
                        self.languages[file],
                    )
                }
            })
            .collect();
        Ok(Some(StagedFile {
            file: file.to_string(),
            project: self.wp.name.clone(),
            language: self.languages[file].to_string(),
            content_hash: self.content_hashes[file].clone(),
            merkle_hash: self.merkle[file].clone(),
            secrets: self.learnt.holds(file),
            concealed: false,
            facts: ff,
            docs,
        }))
    }
}

fn write_staged(store: &Store, s: &StagedFile) -> Result<(), StoreError> {
    store.upsert_file(&FileFact {
        path: s.file.clone(),
        project: s.project.clone(),
        language: s.language.clone(),
        content_hash: s.content_hash.clone(),
        merkle_hash: s.merkle_hash.clone(),
        secrets: s.secrets,
        concealed: s.concealed,
    })?;
    let symbols: Vec<(&SymbolFact, &str)> = s
        .facts
        .symbols
        .iter()
        .zip(&s.docs)
        .map(|(sym, doc)| (sym, doc.as_str()))
        .collect();
    store.upsert_symbols(&symbols)?;
    for e in &s.facts.edges {
        store.upsert_edge(e)?;
    }
    for r in &s.facts.refs {
        store.upsert_ref(r)?;
    }
    for e in &s.facts.effects {
        store.upsert_effect(e)?;
    }
    for e in &s.facts.entry_points {
        store.upsert_entry_point(e)?;
    }
    Ok(())
}

pub mod frontend;

#[cfg(test)]
mod tests;
