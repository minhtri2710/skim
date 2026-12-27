//! Language-server backend (src/lsp/backend.ts): opt-in exact call targets and references from local servers.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::fsx;
use client::{LspClient, LspError};
use skim_core::js::{self, Value};
use skim_core::model::{EdgeFact, Provenance, SymbolFact, sha256};

/// Languages with an LSP server configuration, and their LSP language ids, in the reference's key order.
pub const LSP_LANGUAGES: &[(&str, &str)] = &[
    ("python", "python"),
    ("go", "go"),
    ("java", "java"),
    ("rust", "rust"),
    ("csharp", "csharp"),
];

/// Defaults, used only when lsp.enabled is true and the binary is on PATH.
pub fn default_server(lang: &str) -> &'static [&'static str] {
    match lang {
        "python" => &["pyright-langserver", "--stdio"],
        "go" => &["gopls"],
        "java" => &["jdtls"],
        "rust" => &["rust-analyzer"],
        _ => &["csharp-ls"],
    }
}

/// A call site the scope resolver left unresolved or below the typed confidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspSite {
    pub file: String,
    pub from_id: String,
    /// 1-based line of the call (the edge's line).
    pub line: i64,
    /// 0-based line and UTF-16 character of the called name.
    pub name_line: i64,
    pub name_col: i64,
    /// (toId, kind) of the scope edges of this call that an answer replaces.
    pub replaces: Vec<(String, String)>,
}

/// The key of an edge an LSP answer can supersede: fromId|toId|kind|line.
pub fn edge_key(from_id: &str, to_id: &str, kind: &str, line: i64) -> String {
    format!("{from_id}|{to_id}|{kind}|{line}")
}

fn is_executable_file(p: &str) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    if !m.is_file() {
        return false;
    }
    let c = std::ffi::CString::new(p).unwrap_or_default();
    // SAFETY: access only reads the NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

fn cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Bun.which(command): a name with a slash resolves against the working directory (one leading "./" dropped),
/// a bare name is looked up in each PATH entry; the first executable regular file, unnormalized, or None.
pub fn which(command: &str) -> Option<String> {
    if command.is_empty() {
        return None;
    }
    if command.contains('/') {
        let p = if command.starts_with('/') {
            command.to_string()
        } else {
            format!(
                "{}/{}",
                cwd(),
                command.strip_prefix("./").unwrap_or(command)
            )
        };
        return is_executable_file(&p).then_some(p);
    }
    let path = std::env::var("PATH").unwrap_or_default();
    for entry in path.split(':').filter(|e| !e.is_empty()) {
        let dir = if entry.starts_with('/') {
            entry.to_string()
        } else {
            format!("{}/{entry}", cwd())
        };
        let p = if dir.ends_with('/') {
            format!("{dir}{command}")
        } else {
            format!("{dir}/{command}")
        };
        if is_executable_file(&p) {
            return Some(p);
        }
    }
    None
}

/// Identity of a server binary without starting it: JSON [command, resolved path, size, mtimeMs].
fn server_identity(command: &[String]) -> Result<Option<String>, String> {
    let Some(bin) = which(&command[0]) else {
        return Ok(None);
    };
    let st = crate::fsx::stat(Path::new(&bin))?;
    let cmd = Value::Array(command.iter().map(|c| Value::String(c.clone())).collect());
    Ok(Some(format!(
        "[{},{},{},{}]",
        cmd.to_json(),
        js::quote(&bin),
        js::number_to_string(st.len() as f64),
        js::number_to_string(crate::fsx::mtime_ms(&st))
    )))
}

/// The LSP settings and server identity for a single language ("" when LSP is off or the language has no LSP
/// server configuration). Allows callers to scope index invalidation per language rather than coupling all 5
/// language server binaries together.
pub fn lsp_salt_for_language(lsp: &Value, lang: &str) -> Result<String, String> {
    let o = lsp.as_object();
    if !matches!(o.and_then(|o| o.get("enabled")), Some(Value::Bool(true))) {
        return Ok(String::new());
    }
    if lsp_language(lang).is_none() {
        return Ok(String::new());
    }
    let server_cfg = o
        .and_then(|o| o.get("servers"))
        .and_then(Value::as_object)
        .and_then(|s| s.get(lang))
        .cloned()
        .unwrap_or(Value::Null);
    let command = command_of(lsp, lang);
    let id = match server_identity(&command)? {
        Some(s) => js::quote(&s),
        None => "null".into(),
    };
    Ok(format!(
        "[{},{},{}]",
        js::quote(lang),
        server_cfg.to_json(),
        id
    ))
}

/// The LSP settings and server identities that change extraction results, for the index salt ("" when off).
pub fn lsp_salt(lsp: &Value) -> Result<String, String> {
    let o = lsp.as_object();
    if !matches!(o.and_then(|o| o.get("enabled")), Some(Value::Bool(true))) {
        return Ok(String::new());
    }
    let servers = o
        .and_then(|o| o.get("servers"))
        .cloned()
        .unwrap_or(Value::Object(js::Object::new()));
    let mut ids = Vec::new();
    for (lang, _) in LSP_LANGUAGES {
        let command = command_of(lsp, lang);
        ids.push(match server_identity(&command)? {
            Some(s) => js::quote(&s),
            None => "null".into(),
        });
    }
    Ok(format!("[{},[{}]]", servers.to_json(), ids.join(",")))
}

pub mod client;

/// Confidence of a call edge whose target a language server reported.
pub const LSP_CONFIDENCE: f64 = 0.95;
const CACHE_FILE: &str = "lsp-cache.json";
const SKIM_DIR: &str = ".skim";

/// What the backend needs from the index run of one workspace project.
pub struct LspProject<'a> {
    /// Absolute project root (the server's workspace folder).
    pub root: &'a str,
    pub abs_path: &'a dyn Fn(&str) -> Result<String, String>,
    /// Logical path of an absolute path, or None outside the workspace.
    pub from_absolute: &'a dyn Fn(&str) -> Option<String>,
    /// Symbols of a project file (any language), or none for files skim does not analyze.
    pub symbols: &'a dyn Fn(&str) -> Result<Vec<SymbolFact>, String>,
    pub content_hash: &'a dyn Fn(&str) -> Option<String>,
    pub language: &'a dyn Fn(&str) -> Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
struct Target {
    file: String,
    line: Value,
    character: Value,
    hash: String,
}

/// file -> (key of the file's state and server, answers by "line:col"), as lsp-cache.json holds it.
type Cache = BTreeMap<String, (String, js::Object)>;

pub struct LspResult {
    pub edges: Vec<EdgeFact>,
    /// Scope edges superseded by an LSP answer (fromId|toId|kind|line).
    pub superseded: HashSet<String>,
    pub caveats: Vec<String>,
    /// Requests sent to language servers in this run (initialize and shutdown included).
    pub requests: i64,
    /// Files whose text on disk is not the one of their content hash: nothing was asked or cached for them.
    pub changed: Vec<String>,
}

/// The configured command of a language's server, or its default.
fn command_of(config: &Value, lang: &str) -> Vec<String> {
    let configured = config
        .as_object()
        .and_then(|o| o.get("servers"))
        .and_then(Value::as_object)
        .and_then(|s| s.get(lang))
        .and_then(Value::as_object)
        .and_then(|s| s.get("command"))
        .and_then(Value::as_array);
    match configured {
        Some(c) => c
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        None => default_server(lang).iter().map(|s| s.to_string()).collect(),
    }
}

fn number(config: &Value, key: &str) -> f64 {
    config
        .as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_f64)
        .unwrap_or(f64::NAN)
}

fn enabled(config: &Value) -> bool {
    matches!(
        config.as_object().and_then(|o| o.get("enabled")),
        Some(Value::Bool(true))
    )
}

fn lsp_language(lang: &str) -> Option<&'static str> {
    LSP_LANGUAGES
        .iter()
        .find(|(l, _)| *l == lang)
        .map(|(_, id)| *id)
}

fn describe(e: &LspError, timeout_ms: f64) -> String {
    match e {
        LspError::Timeout(_) => format!(
            "no answer within {} ms, killed",
            js::number_to_string(timeout_ms)
        ),
        LspError::Failed(m) => m.clone(),
    }
}

/// Reads lsp-cache.json; a missing, corrupt or foreign cache only costs requests. Entries of another shape than the
/// one writeCache produces are dropped (the reference failed on them; skim alone writes this file).
fn read_cache(path: &Path) -> Cache {
    let mut cache = Cache::new();
    let Ok(text) = fsx::read_utf8(path) else {
        return cache;
    };
    let Ok(v) = js::parse_json(&text) else {
        return cache;
    };
    let Some(files) = v
        .as_object()
        .and_then(|o| o.get("files"))
        .and_then(Value::as_object)
    else {
        return cache;
    };
    for (file, entry) in files.iter() {
        let e = entry.as_object();
        let key = e.and_then(|e| e.get("key")).and_then(Value::as_str);
        let answers = e.and_then(|e| e.get("answers")).and_then(Value::as_object);
        if let (Some(k), Some(a)) = (key, answers) {
            cache.insert(file, (k.to_string(), a.clone()));
        }
    }
    cache
}

fn write_cache(path: &Path, cache: &Cache) -> Result<(), String> {
    fsx::mkdir_all(path.parent().unwrap())?;
    let mut files: Vec<(&String, &(String, js::Object))> = cache.iter().collect();
    files.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
    let body: Vec<String> = files
        .iter()
        .map(|(f, (k, a))| {
            format!(
                "{}:{{\"key\":{},\"answers\":{}}}",
                js::quote(f),
                js::quote(k),
                Value::Object(a.clone()).to_json()
            )
        })
        .collect();
    let payload = format!("{{\"files\":{{{}}}}}", body.join(","));
    fsx::write_atomic(path, payload.as_bytes()).map_err(|e| fsx::message(&e, "open", Some(path)))
}

fn targets_of(answer: &Value) -> Option<Vec<Target>> {
    let list = answer.as_object()?.get("targets")?.as_array()?;
    list.iter()
        .map(|t| {
            let o = t.as_object()?;
            Some(Target {
                file: o.get("file")?.as_str()?.to_string(),
                line: o.get("line").cloned().unwrap_or(Value::Null),
                character: o.get("character").cloned().unwrap_or(Value::Null),
                hash: o.get("hash")?.as_str()?.to_string(),
            })
        })
        .collect()
}

fn answer_js(targets: &[Target]) -> Value {
    let t = targets
        .iter()
        .map(|t| {
            Value::Object(
                [
                    ("file", Value::String(t.file.clone())),
                    ("line", t.line.clone()),
                    ("character", t.character.clone()),
                    ("hash", Value::String(t.hash.clone())),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            )
        })
        .collect();
    Value::Object(
        [("targets".to_string(), Value::Array(t))]
            .into_iter()
            .collect(),
    )
}

/// An answer is usable while every target file still has the content it was answered for.
fn valid(answer: Option<&Value>, p: &LspProject) -> Option<Vec<Target>> {
    let targets = targets_of(answer?)?;
    targets
        .iter()
        .all(|t| (p.content_hash)(&t.file).as_deref() == Some(t.hash.as_str()))
        .then_some(targets)
}

/// The logical path of a reported location, through the real path when the given one is outside the workspace.
fn logical_of(
    uri: &str,
    from_absolute: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    if !uri.starts_with("file:") {
        return Ok(None);
    }
    let abs = crate::url::file_url_to_path(uri)?;
    let mut file = from_absolute(&abs);
    if file.is_none() && Path::new(&abs).exists() {
        file = from_absolute(&fsx::realpath(Path::new(&abs))?.to_string_lossy());
    }
    Ok(file)
}

fn to_targets(locs: &[client::LspLocation], p: &LspProject) -> Result<Vec<Target>, String> {
    let mut out = Vec::new();
    for l in locs {
        let Some(file) = logical_of(&l.uri, p.from_absolute)? else {
            continue;
        };
        let Some(hash) = (p.content_hash)(&file) else {
            continue;
        };
        let (Some(line), Some(character)) = (l.line.clone(), l.character.clone()) else {
            // JSON.stringify drops an undefined property; the cached answer then never matches a symbol
            out.push(Target {
                file,
                line: l.line.clone().unwrap_or(Value::Null),
                character: l.character.clone().unwrap_or(Value::Null),
                hash,
            });
            continue;
        };
        out.push(Target {
            file,
            line,
            character,
            hash,
        });
    }
    Ok(out)
}

/// JS arithmetic x + 1 on a JSON value, as far as a comparison with a number goes (NaN when it is not a number).
fn plus_one(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n + 1.0,
        Value::Null => 1.0,
        Value::Bool(b) => f64::from(u8::from(*b)) + 1.0,
        _ => f64::NAN,
    }
}

/// The innermost symbol whose range contains the position (0-based line and character).
fn symbol_at<'s>(
    symbols: &'s [SymbolFact],
    line: &Value,
    character: &Value,
) -> Option<&'s SymbolFact> {
    let (l, c) = (plus_one(line), plus_one(character));
    let mut best: Option<&SymbolFact> = None;
    for s in symbols {
        if s.kind == "module" {
            continue;
        }
        let r = &s.range;
        let (sl, sc, el, ec) = (
            r.start_line as f64,
            r.start_col as f64,
            r.end_line as f64,
            r.end_col as f64,
        );
        let after = l > sl || (l == sl && c >= sc);
        let before = l < el || (l == el && c < ec);
        if !after || !before {
            continue;
        }
        if best.is_none_or(|b| {
            r.start_line > b.range.start_line
                || (r.start_line == b.range.start_line && r.start_col >= b.range.start_col)
        }) {
            best = Some(s);
        }
    }
    best
}

fn add_edges(
    site: &LspSite,
    targets: &[Target],
    p: &LspProject,
    result: &mut LspResult,
) -> Result<(), String> {
    let mut found = Vec::new();
    for t in targets {
        let symbols = (p.symbols)(&t.file)?;
        if let Some(s) = symbol_at(&symbols, &t.line, &t.character).filter(|s| s.id != site.from_id)
        {
            found.push(s.clone());
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    for (to_id, kind) in &site.replaces {
        result
            .superseded
            .insert(edge_key(&site.from_id, to_id, kind, site.line));
    }
    for t in found {
        result.edges.push(EdgeFact {
            from_id: site.from_id.clone(),
            to_id: t.id.clone(),
            kind: if t.kind == "class" {
                "instantiates"
            } else {
                "calls"
            }
            .into(),
            dependency_types: None,
            provenance: Provenance {
                source: "lsp".into(),
                file: site.file.clone(),
                start_line: site.line,
                end_line: site.line,
                confidence: LSP_CONFIDENCE,
                detail: "textDocument/definition".into(),
            },
        });
    }
    Ok(())
}

fn pos(s: &LspSite) -> String {
    format!("{}:{}", s.name_line, s.name_col)
}

/// Asks language servers for the definition at each site, maps the answer to a project symbol and returns "lsp"
/// edges. Answers are cached in <workspace>/.skim/lsp-cache.json per file, keyed by the file's content hash and the
/// server identity, and per position, so unchanged files make no requests; an answer is reused only while every file
/// it points into keeps the content hash it was answered for.
pub fn resolve_with_lsp(
    config: &Value,
    workspace_root: &str,
    p: &LspProject,
    sites: &[LspSite],
) -> Result<LspResult, String> {
    let mut result = LspResult {
        edges: Vec::new(),
        superseded: HashSet::new(),
        caveats: Vec::new(),
        requests: 0,
        changed: Vec::new(),
    };
    if !enabled(config) || sites.is_empty() {
        return Ok(result);
    }
    let cache_path = Path::new(workspace_root).join(SKIM_DIR).join(CACHE_FILE);
    let mut cache = read_cache(&cache_path);
    let mut dirty = prune_cache(&mut cache, p);
    let mut by_lang: BTreeMap<&'static str, Vec<&LspSite>> = BTreeMap::new();
    for s in sites {
        let Some(lang) = (p.language)(&s.file).filter(|l| lsp_language(l).is_some()) else {
            continue;
        };
        by_lang.entry(lang).or_default().push(s);
    }
    for (lang, lang_sites) in &by_lang {
        let command = command_of(config, lang);
        let Some(identity) = server_identity(&command)? else {
            result.caveats.push(format!(
                "lsp: {lang} server '{}' is not on PATH; {lang} calls use scope resolution only",
                command[0]
            ));
            continue;
        };
        resolve_language(
            lang,
            &command,
            &identity,
            config,
            p,
            lang_sites,
            &mut cache,
            &mut dirty,
            &mut result,
        )?;
    }
    if dirty {
        write_cache(&cache_path, &cache)?;
    }
    // edges with one key are equal, so their order does not matter
    result.edges.sort_by(|a, b| {
        js::cmp_utf16(
            &edge_key(&a.from_id, &a.to_id, &a.kind, a.provenance.start_line),
            &edge_key(&b.from_id, &b.to_id, &b.kind, b.provenance.start_line),
        )
    });
    Ok(result)
}

/// Drops entries of the project's files that are gone; the cache is the workspace's, so those of its other projects
/// stay. Returns true if anything was removed.
fn prune_cache(cache: &mut Cache, p: &LspProject) -> bool {
    let before = cache.len();
    cache.retain(|file, _| (p.abs_path)(file).is_err() || (p.content_hash)(file).is_some());
    cache.len() != before
}

#[allow(clippy::too_many_arguments)]
fn resolve_language(
    lang: &str,
    command: &[String],
    identity: &str,
    config: &Value,
    p: &LspProject,
    sites: &[&LspSite],
    cache: &mut Cache,
    dirty: &mut bool,
    result: &mut LspResult,
) -> Result<(), String> {
    let timeout_ms = number(config, "timeoutMs");
    let concurrency = number(config, "concurrency");
    let mut by_file: BTreeMap<&str, Vec<&LspSite>> = BTreeMap::new();
    for s in sites {
        by_file.entry(s.file.as_str()).or_default().push(s);
    }
    let mut files: Vec<&str> = by_file.keys().copied().collect();
    files.sort_by(|a, b| js::cmp_utf16(a, b));
    let mut client: Option<LspClient> = None;
    let mut failure: Option<String> = None;
    let run = || -> Result<(), String> {
        for file in files {
            let hash = (p.content_hash)(file).unwrap_or_default();
            let key = sha256(&format!("[{},{}]", js::quote(identity), js::quote(&hash)));
            let entry = match cache.get(file) {
                Some((k, a)) if *k == key => a.clone(),
                _ => js::Object::new(),
            };
            let mut answers = entry;
            let file_sites = &by_file[file];
            let missing: Vec<&&LspSite> = file_sites
                .iter()
                .filter(|s| valid(answers.get(&pos(s)), p).is_none())
                .collect();
            if !missing.is_empty() && failure.is_none() {
                let abs = (p.abs_path)(file)?;
                let text = fsx::read_utf8(Path::new(&abs))?;
                // answers about another text than the hashed one would be cached under that hash
                if sha256(&text) != hash {
                    result.changed.push(file.to_string());
                    continue;
                }
                if client.is_none() {
                    let mut c = LspClient::new(command, p.root, timeout_ms)?;
                    if let Err(e) = c.initialize(&crate::url::path_to_file_url(p.root)) {
                        let why = describe(&e, timeout_ms);
                        c.kill(LspError::Failed(why.clone()));
                        failure = Some(why);
                    }
                    client = Some(c);
                }
                if failure.is_none() {
                    let c = client.as_mut().unwrap();
                    let uri = crate::url::path_to_file_url(&abs);
                    if let Err(e) = c.did_open(&uri, lsp_language(lang).unwrap(), &text) {
                        failure = Some(describe(&e, timeout_ms));
                    }
                    // one request per distinct position, the last site of a position kept, in first-seen order
                    let mut queue: Vec<&LspSite> = Vec::new();
                    for s in &missing {
                        match queue.iter().position(|q| pos(q) == pos(s)) {
                            Some(i) => queue[i] = s,
                            None => queue.push(s),
                        }
                    }
                    let workers = (concurrency.min(queue.len() as f64)).max(0.0) as usize;
                    let mut queue = std::collections::VecDeque::from(queue);
                    // each worker keeps one request in flight and takes the next site when it settles
                    let mut in_flight: Vec<(i64, &LspSite)> = Vec::new();
                    for _ in 0..workers {
                        if failure.is_some() {
                            break;
                        }
                        if let Some(s) = queue.pop_front() {
                            match c.send_definition(&uri, s.name_line, s.name_col) {
                                Ok(id) => in_flight.push((id, s)),
                                Err(e) => failure = Some(describe(&e, timeout_ms)),
                            }
                        }
                    }
                    while !in_flight.is_empty() {
                        let ids: Vec<i64> = in_flight.iter().map(|(id, _)| *id).collect();
                        let (id, r) = c.wait_any(&ids);
                        let k = in_flight.iter().position(|(i, _)| *i == id).unwrap();
                        let (_, s) = in_flight.remove(k);
                        match r
                            .map_err(|e| describe(&e, timeout_ms))
                            .and_then(|v| to_targets(&client::locations(&v)?, p))
                        {
                            Ok(targets) => {
                                answers.insert(pos(s), answer_js(&targets));
                            }
                            Err(why) => failure = Some(why),
                        }
                        if failure.is_none()
                            && let Some(next) = queue.pop_front()
                        {
                            match c.send_definition(&uri, next.name_line, next.name_col) {
                                Ok(id) => in_flight.push((id, next)),
                                Err(e) => failure = Some(describe(&e, timeout_ms)),
                            }
                        }
                    }
                    if failure.is_none()
                        && let Err(e) = c.notify(
                            "textDocument/didClose",
                            js::parse_json(&format!(
                                "{{\"textDocument\":{{\"uri\":{}}}}}",
                                js::quote(&uri)
                            ))
                            .unwrap(),
                        )
                    {
                        failure = Some(describe(&e, timeout_ms));
                    }
                }
            }
            for s in file_sites {
                if let Some(targets) = valid(answers.get(&pos(s)), p) {
                    add_edges(s, &targets, p, result)?;
                }
            }
            let next_entry = (key, answers);
            if cache.get(file) != Some(&next_entry) {
                cache.insert(file.to_string(), next_entry);
                *dirty = true;
            }
        }
        Ok(())
    };
    let outcome = run();
    if let Some(mut c) = client {
        c.close();
        result.requests += c.requests;
    }
    outcome?;
    if let Some(why) = failure {
        result.caveats.push(format!("lsp: {lang} server '{}' failed ({why}); remaining {lang} calls use scope resolution only", command[0]));
    }
    Ok(())
}

/// Logical path and 0-based position of each reference a server reported inside the workspace, and the caveats.
pub struct LspReferences {
    pub locations: Vec<(String, Value, Value)>,
    pub caveats: Vec<String>,
}

/// textDocument/references at a symbol's name (opt-in, at query time, not cached: the answer depends on every file of
/// the project). A missing, failing or slow server is a caveat and yields no locations.
pub fn lsp_references(
    config: &Value,
    lang: &str,
    root: &str,
    abs_path: &str,
    from_absolute: &dyn Fn(&str) -> Option<String>,
    line: i64,
    character: i64,
) -> Result<LspReferences, String> {
    let none = |c: Vec<String>| {
        Ok(LspReferences {
            locations: Vec::new(),
            caveats: c,
        })
    };
    let Some(language_id) = lsp_language(lang).filter(|_| enabled(config)) else {
        return none(Vec::new());
    };
    let command = command_of(config, lang);
    if server_identity(&command)?.is_none() {
        return none(vec![format!(
            "lsp: {lang} server '{}' is not on PATH; references come from the index only",
            command[0]
        )]);
    }
    let timeout_ms = number(config, "timeoutMs");
    let mut c = LspClient::new(&command, root, timeout_ms)?;
    let ask = |c: &mut LspClient| -> Result<Vec<(String, Value, Value)>, LspError> {
        c.initialize(&crate::url::path_to_file_url(root))?;
        let uri = crate::url::path_to_file_url(abs_path);
        c.did_open(
            &uri,
            language_id,
            &fsx::read_utf8(Path::new(abs_path)).map_err(LspError::Failed)?,
        )?;
        let locs = c
            .references(&uri, line, character)
            .map_err(LspError::Failed)?;
        let mut out = Vec::new();
        for l in locs {
            if let Some(f) = logical_of(&l.uri, from_absolute).map_err(LspError::Failed)? {
                out.push((
                    f,
                    l.line.unwrap_or(Value::Null),
                    l.character.unwrap_or(Value::Null),
                ));
            }
        }
        Ok(out)
    };
    let r = ask(&mut c);
    let out = match r {
        Ok(locations) => LspReferences {
            locations,
            caveats: Vec::new(),
        },
        Err(e) => {
            let why = describe(&e, timeout_ms);
            c.kill(LspError::Failed(why.clone()));
            LspReferences {
                locations: Vec::new(),
                caveats: vec![format!(
                    "lsp: {lang} server '{}' failed ({why}); references come from the index only",
                    command[0]
                )],
            }
        }
    };
    c.close();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;
    use std::os::unix::fs::PermissionsExt;

    /// Server identities of configured absolute commands against the reference (tests/fixtures/lsp-salt.json):
    /// executable regular files only, the path as given, size and fractional mtimeMs.
    /// The fake language server of the LSP tests (test/fixtures/lsp/fake-server.ts), run as this test binary with
    /// the filter "lsp::tests::fake_server" and a path ending in fake.json: { root, log, hang, answers, references }.
    /// It answers definitions and references from its tables, logs every method it receives, and with hang never
    /// answers a definition or references request. Without such an argument it does nothing.
    #[test]
    fn fake_server() {
        use std::io::{Read, Write};
        let Some(cfg) = std::env::args().find(|a| a.ends_with("fake.json")) else {
            return;
        };
        let config = js::parse_json(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let get = |k: &str| {
            config
                .as_object()
                .unwrap()
                .get(k)
                .cloned()
                .unwrap_or(Value::Null)
        };
        let root = get("root").as_str().unwrap().to_string();
        let log = get("log").as_str().unwrap().to_string();
        let hang = get("hang") == Value::Bool(true);
        let append = |line: &str| {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .unwrap();
            f.write_all(format!("{line}\n").as_bytes()).unwrap();
        };
        append(&format!("pid {}", std::process::id()));
        let send = |msg: String| {
            let mut out = std::io::stdout().lock();
            out.write_all(format!("Content-Length: {}\r\n\r\n{msg}", msg.len()).as_bytes())
                .unwrap();
            out.flush().unwrap();
        };
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 65536];
        let mut stdin = std::io::stdin().lock();
        loop {
            let n = stdin.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                std::process::exit(0);
            }
            buf.extend_from_slice(&chunk[..n]);
            while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                let len: usize = header
                    .split("content-length: ")
                    .nth(1)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                if buf.len() < end + 4 + len {
                    break;
                }
                let msg =
                    js::parse_json(&String::from_utf8_lossy(&buf[end + 4..end + 4 + len])).unwrap();
                buf.drain(..end + 4 + len);
                let m = msg.as_object().unwrap();
                let method = m.get("method").unwrap().as_str().unwrap().to_string();
                append(&method);
                let Some(id) = m.get("id").map(Value::to_json) else {
                    if method == "exit" {
                        std::process::exit(0);
                    }
                    continue;
                };
                let result = match method.as_str() {
                    "initialize" => "{\"capabilities\":{\"definitionProvider\":true}}".to_string(),
                    "textDocument/definition" | "textDocument/references" => {
                        if hang {
                            continue;
                        }
                        let params = m.get("params").unwrap().as_object().unwrap();
                        let uri = params
                            .get("textDocument")
                            .unwrap()
                            .as_object()
                            .unwrap()
                            .get("uri")
                            .unwrap()
                            .as_str()
                            .unwrap();
                        let file =
                            crate::npath::basename(&crate::url::file_url_to_path(uri).unwrap());
                        let p = params.get("position").unwrap();
                        let key = format!(
                            "{file}:{}:{}",
                            p.as_object().unwrap().get("line").unwrap().to_json(),
                            p.as_object().unwrap().get("character").unwrap().to_json()
                        );
                        let table = get(if method == "textDocument/definition" {
                            "answers"
                        } else {
                            "references"
                        });
                        let list = table
                            .as_object()
                            .and_then(|t| t.get(&key))
                            .and_then(Value::as_array)
                            .map(<[Value]>::to_vec)
                            .unwrap_or_default();
                        let locs: Vec<String> = list
                            .iter()
                            .map(|a| {
                                let a = a.as_object().unwrap();
                                let (line, ch) = (a.get("line").unwrap().as_f64().unwrap(), a.get("character").unwrap().as_f64().unwrap());
                                let uri = crate::url::path_to_file_url(&format!("{root}/{}", a.get("file").unwrap().as_str().unwrap()));
                                format!("{{\"uri\":{},\"range\":{{\"start\":{{\"line\":{line},\"character\":{ch}}},\"end\":{{\"line\":{line},\"character\":{}}}}}}}", js::quote(&uri), ch + 1.0)
                            })
                            .collect();
                        format!("[{}]", locs.join(","))
                    }
                    _ => "null".to_string(),
                };
                send(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}"
                ));
            }
        }
    }

    #[test]
    fn salt_matches_reference() {
        let tmp = TmpDir::new("lsp");
        std::fs::create_dir_all(tmp.join("dir")).unwrap();
        let d = std::fs::canonicalize(&tmp)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let srv = tmp.join("srv");
        std::fs::write(&srv, "abc").unwrap();
        std::fs::set_permissions(&srv, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_000_000_000_500);
        std::fs::File::options()
            .write(true)
            .open(&srv)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(t))
            .unwrap();
        std::fs::write(tmp.join("noexec"), "abcd").unwrap();
        std::fs::set_permissions(tmp.join("noexec"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        let cases = js::parse_json(include_str!("../../tests/fixtures/lsp-salt.json")).unwrap();
        for c in cases.as_array().unwrap() {
            let o = c.as_object().unwrap();
            let config =
                js::parse_json(&o.get("config").unwrap().to_json().replace("<D>", &d)).unwrap();
            assert_eq!(
                lsp_salt(&config).unwrap().replace(&d, "<D>"),
                o.get("salt").unwrap().as_str().unwrap()
            );
        }
    }

    #[test]
    fn lsp_salt_for_language_isolates_unrelated_servers() {
        let tmp = TmpDir::new("lsp-salt-lang");
        let py = tmp.join("py-srv");
        let go = tmp.join("go-srv");
        std::fs::write(&py, "v1").unwrap();
        std::fs::write(&go, "v1").unwrap();
        std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&go, std::fs::Permissions::from_mode(0o755)).unwrap();
        let make_cfg = |py_bin: &Path, go_bin: &Path| {
            js::parse_json(&format!(
                r#"{{"enabled":true,"servers":{{"python":{{"command":[{}]}},"go":{{"command":[{}]}}}}}}"#,
                js::quote(&py_bin.to_string_lossy()),
                js::quote(&go_bin.to_string_lossy()),
            ))
            .unwrap()
        };
        let cfg1 = make_cfg(&py, &go);
        let py_salt_1 = lsp_salt_for_language(&cfg1, "python").unwrap();
        let go_salt_1 = lsp_salt_for_language(&cfg1, "go").unwrap();
        assert!(!py_salt_1.is_empty());
        assert!(!go_salt_1.is_empty());
        assert!(
            lsp_salt_for_language(&cfg1, "typescript")
                .unwrap()
                .is_empty()
        );

        // Changing the Go binary invalidates Go's salt without touching Python's salt.
        std::fs::write(&go, "v2-longer").unwrap();
        let py_salt_2 = lsp_salt_for_language(&cfg1, "python").unwrap();
        let go_salt_2 = lsp_salt_for_language(&cfg1, "go").unwrap();
        assert_eq!(py_salt_1, py_salt_2);
        assert_ne!(go_salt_1, go_salt_2);
    }

    #[test]
    fn cache_prunes_deleted_files_and_skips_write_when_clean() {
        let tmp = TmpDir::new("lsp-cache-dirty");
        let root = tmp.to_string_lossy().into_owned();
        let cache_path = tmp.join(SKIM_DIR).join(CACHE_FILE);
        let mut initial = Cache::new();
        initial.insert(
            "app/gone.py".to_string(),
            ("k-gone".to_string(), js::Object::new()),
        );
        initial.insert(
            "app/keep.py".to_string(),
            ("k-keep".to_string(), js::Object::new()),
        );
        initial.insert(
            "other/main.py".to_string(),
            ("k-other".to_string(), js::Object::new()),
        );
        write_cache(&cache_path, &initial).unwrap();

        let p = LspProject {
            root: &root,
            abs_path: &|f| {
                f.strip_prefix("app/")
                    .map(|rest| format!("{root}/{rest}"))
                    .ok_or_else(|| format!("not a file of this project: {f}"))
            },
            from_absolute: &|_| None,
            symbols: &|_| Ok(Vec::new()),
            content_hash: &|f| (f == "app/keep.py").then(|| "h-keep".to_string()),
            language: &|_| Some("python"),
        };
        let mut loaded = read_cache(&cache_path);
        assert!(prune_cache(&mut loaded, &p));
        assert!(!loaded.contains_key("app/gone.py"));
        assert!(loaded.contains_key("app/keep.py"));
        assert!(
            loaded.contains_key("other/main.py"),
            "another project's entry stays"
        );
        // A second prune with no deleted files is clean.
        assert!(!prune_cache(&mut loaded, &p));
    }
}
