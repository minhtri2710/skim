//! Opt-in semantic ranking of symbols. Nothing is sent unless the command line names a provider for this one invocation
//! (skim embed <provider>, discover --embed <provider>); System-1 consent does not enable it, nor this System-1. The
//! endpoint, model and key come from the process environment, never from the repository, and no redirect is followed.
//! Two documented wires and nothing else:
//! - ollama: POST <root>/api/embed {"model", "input": [..]} -> {"embeddings": [[..]]} (default root
//!   http://localhost:11434, the model is always named by the user)
//! - openai: POST <root>/v1/embeddings {"model", "input": [..], "encoding_format": "float"} ->
//!   {"data": [{"index", "embedding": [..]}]} (default root https://api.openai.com with OPENAI_API_KEY, model
//!   text-embedding-3-small; at most 2048 inputs per request)
//!
//! skim embed sends the redacted text of each symbol whose text changed and keeps its vector as int8 in
//! .skim/vectors.db, apart from the index: check, index, blast and every command without --embed never open it. A
//! vector is current while its file has the hash it was embedded from, under the same provider and model. Another model
//! fills a next set that replaces the vectors in use only once it holds every symbol, and --dry-run only reads. discover
//! --embed fuses the text, vector and call-graph ranks by reciprocal rank (RRF) and ranks the other symbols by text
//! and call graph only, saying how many.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde_json::{Value as Json, json};

use crate::decide::ask::quotable;
use crate::decide::provider::Caps;
use crate::error::{Error, Result};
use crate::npath;
use crate::ops::Session;
use crate::scan::conceal::{Concealer, holds_secret, redact_secrets};
use crate::store::search::doc_comment;
use crate::store::{SKIM_DIR, Store};
use skim_core::js::{self, Value};
use skim_core::model::{SymbolFact, sha256};
use skim_core::output::packet::{Packet, Section, obj};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Ollama,
    OpenAi,
}

pub const PROVIDERS: &[&str] = &["ollama", "openai"];
pub const ENDPOINT_VAR: &str = "SKIM_EMBED_ENDPOINT";
pub const MODEL_VAR: &str = "SKIM_EMBED_MODEL";
/// The key of an endpoint that is not a provider's public host.
pub const KEY_VAR: &str = "SKIM_EMBED_API_KEY";
pub const VECTORS_DB: &str = "vectors.db";
const TIMEOUT: Duration = Duration::from_secs(60);
/// Inputs per request.
pub const BATCH: usize = 64;
/// UTF-16 units of one input: a symbol's text is cut here, after redaction.
const MAX_INPUT: usize = 2000;
const MAX_DIMS: usize = 8192;
/// Candidates of the text and vector rankings that the fusion sees.
const LEXICAL_CANDIDATES: usize = 100;
const VECTOR_CANDIDATES: usize = 50;
/// Each ranking adds 1 / (RRF_K + rank) to a symbol.
const RRF_K: f64 = 60.0;
/// What a symbol's text is made of; part of every fingerprint, so a change of it embeds everything again.
const TEXT_POLICY: &str = "skim-embed-text 1";

impl Provider {
    pub fn parse(name: &str) -> Option<Provider> {
        match name {
            "ollama" => Some(Provider::Ollama),
            "openai" => Some(Provider::OpenAi),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Ollama => "ollama",
            Provider::OpenAi => "openai",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Provider::Ollama => "/api/embed",
            Provider::OpenAi => "/v1/embeddings",
        }
    }

    /// The default server root and, for a public host, the variable of its key.
    fn default_root(self) -> (&'static str, Option<&'static str>) {
        match self {
            Provider::Ollama => ("http://localhost:11434", None),
            Provider::OpenAi => ("https://api.openai.com", Some("OPENAI_API_KEY")),
        }
    }

    fn default_model(self) -> Option<&'static str> {
        match self {
            Provider::Ollama => None,
            Provider::OpenAi => Some("text-embedding-3-small"),
        }
    }
}

/// The consent of one invocation to one embedding endpoint. The key is private: it only goes in the authorization header.
#[derive(Clone)]
pub struct Embedder {
    pub provider: Provider,
    /// Server root without a trailing slash.
    pub root: String,
    pub model: String,
    key: Option<String>,
    pub caps: Caps,
    pub dry_run: bool,
    pub timeout: Duration,
}

impl std::fmt::Debug for Embedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Embedder")
            .field("provider", &self.provider)
            .field("root", &self.root)
            .field("model", &self.model)
            .field("key", &self.key.as_ref().map(|_| "<set>"))
            .field("caps", &self.caps)
            .field("dry_run", &self.dry_run)
            .finish()
    }
}

impl Embedder {
    /// The provider named on the command line with the endpoint, model and key of env (the process environment). Fails
    /// closed: an unknown provider, an endpoint that is not an https server root (plain http only on loopback), no
    /// model, or no key for a remote endpoint outside a dry run. A public host's key goes to that host only.
    pub fn consent(
        provider: &str,
        caps: Caps,
        dry_run: bool,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> std::result::Result<Embedder, String> {
        let p = Provider::parse(provider).ok_or_else(|| {
            format!(
                "unknown embedding provider \"{provider}\"; use {}",
                PROVIDERS.join(", ")
            )
        })?;
        let var = |k: &str| {
            env(k)
                .map(|v| js::trim(&v).to_string())
                .filter(|v| !v.is_empty())
        };
        let (default_root, public_key) = p.default_root();
        let given = var(ENDPOINT_VAR).unwrap_or_else(|| default_root.to_string());
        let (root, local) = crate::url::server_root(&given)
            .map_err(|why| format!("embedding endpoint {given} {why}"))?;
        let key_var = match public_key {
            Some(k) if root == default_root => k,
            _ => KEY_VAR,
        };
        let key = var(key_var);
        if key.is_none() && !local && !dry_run {
            return Err(format!("no API key for {root}: set {key_var}"));
        }
        let model = var(MODEL_VAR)
            .or(p.default_model().map(str::to_string))
            .ok_or_else(|| format!("{} has no default model: set {MODEL_VAR}", p.name()))?;
        if model.chars().count() > 200 || model.chars().any(char::is_control) {
            return Err(format!("{MODEL_VAR} must be a model name"));
        }
        Ok(Embedder {
            provider: p,
            root,
            model,
            key,
            caps,
            dry_run,
            timeout: TIMEOUT,
        })
    }

    pub fn url(&self) -> String {
        format!("{}{}", self.root, self.provider.path())
    }

    /// provider:model, the space every stored vector belongs to.
    pub fn label(&self) -> String {
        format!("{}:{}", self.provider.name(), self.model)
    }
}

pub fn request_body(e: &Embedder, inputs: &[String]) -> String {
    match e.provider {
        Provider::Ollama => json!({"model": e.model, "input": inputs}),
        Provider::OpenAi => json!({"model": e.model, "input": inputs, "encoding_format": "float"}),
    }
    .to_string()
}

/// The vectors of a reply to n inputs, in input order: n arrays of one length (dims when given), each of finite
/// numbers and not all zero. The reasons name what is wrong, never what the reply holds.
pub fn parse_reply(
    p: Provider,
    n: usize,
    dims: Option<usize>,
    text: &str,
) -> std::result::Result<Vec<Vec<f32>>, String> {
    let v: Json = serde_json::from_str(text).map_err(|_| "not JSON".to_string())?;
    let raw: Vec<&Json> = match p {
        Provider::Ollama => v
            .get("embeddings")
            .and_then(Json::as_array)
            .ok_or("embeddings: missing")?
            .iter()
            .collect(),
        Provider::OpenAi => {
            let data = v
                .get("data")
                .and_then(Json::as_array)
                .ok_or("data: missing")?;
            let mut slots: Vec<Option<&Json>> = vec![None; data.len()];
            for d in data {
                let i = d
                    .get("index")
                    .and_then(Json::as_u64)
                    .map(|i| i as usize)
                    .filter(|i| *i < data.len())
                    .ok_or("data[].index: missing or out of range")?;
                let e = d.get("embedding").ok_or("data[].embedding: missing")?;
                if slots[i].replace(e).is_some() {
                    return Err("data[].index: repeated".into());
                }
            }
            slots.into_iter().flatten().collect()
        }
    };
    if raw.len() != n {
        return Err(format!("{} vectors for {n} inputs", raw.len()));
    }
    let mut want = dims;
    let mut out = Vec::with_capacity(n);
    for (i, r) in raw.iter().enumerate() {
        let vec: Vec<f32> = r
            .as_array()
            .ok_or_else(|| format!("vector {i}: not an array"))?
            .iter()
            .map(|x| x.as_f64().map(|f| f as f32).filter(|f| f.is_finite()))
            .collect::<Option<_>>()
            .ok_or_else(|| format!("vector {i}: not finite numbers"))?;
        if vec.is_empty() || vec.len() > MAX_DIMS {
            return Err(format!("vector {i}: {} dimensions", vec.len()));
        }
        match want {
            Some(d) if d != vec.len() => {
                return Err(format!("vector {i}: {} dimensions, not {d}", vec.len()));
            }
            _ => want = Some(vec.len()),
        }
        if vec.iter().all(|x| *x == 0.0) {
            return Err(format!("vector {i}: all zero"));
        }
        out.push(vec);
    }
    Ok(out)
}

/// Sends one request and returns the body of a 2xx answer; a failure names the status and the body's size only.
fn post(e: &Embedder, body: &str) -> std::result::Result<String, String> {
    let url = e.url();
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = &e.key {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    let res = crate::http::send("POST", &url, &headers, Some(body), e.timeout).map_err(|_| {
        format!("embedding request to {url} failed: no answer (connection, TLS or timeout)")
    })?;
    if !(200..300).contains(&res.status) {
        return Err(format!(
            "embedding endpoint {url} answered {} ({} byte body not shown)",
            res.status,
            res.body.len()
        ));
    }
    Ok(res.body)
}

fn embed_inputs(
    e: &Embedder,
    inputs: &[String],
    dims: Option<usize>,
) -> std::result::Result<Vec<Vec<f32>>, String> {
    let text = post(e, &request_body(e, inputs))?;
    parse_reply(e.provider, inputs.len(), dims, &text).map_err(|why| {
        format!(
            "embedding endpoint {} returned an invalid reply ({why})",
            e.url()
        )
    })
}

/// int8 of v scaled by its largest magnitude (cosine does not see the scale): one byte per dimension.
pub fn quantize(v: &[f32]) -> Vec<u8> {
    let m = v.iter().fold(0f32, |m, x| m.max(x.abs()));
    v.iter()
        .map(|x| ((x / m * 127.0).round() as i8) as u8)
        .collect()
}

/// Cosine of a query vector and an int8 vector of the same length; None for a zero or mismatched vector.
pub fn cosine(q: &[f32], v: &[u8]) -> Option<f32> {
    if q.len() != v.len() {
        return None;
    }
    let (mut dot, mut qq, mut vv) = (0f32, 0f32, 0f32);
    for (x, b) in q.iter().zip(v) {
        let y = *b as i8 as f32;
        dot += x * y;
        qq += x * x;
        vv += y * y;
    }
    (qq > 0.0 && vv > 0.0).then(|| dot / (qq.sqrt() * vv.sqrt()))
}

/// Reciprocal rank fusion of rankings given as (id, rank from 1): the ids by the sum of 1 / (RRF_K + rank) over the
/// rankings that hold them, best first, ties by id.
pub fn rrf(rankings: &[Vec<(String, usize)>]) -> Vec<(String, f64)> {
    let mut score: HashMap<&str, f64> = HashMap::new();
    for r in rankings {
        for (id, rank) in r {
            *score.entry(id).or_default() += 1.0 / (RRF_K + *rank as f64);
        }
    }
    let mut out: Vec<(String, f64)> = score.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Ranks from 1 of ids by key, highest first; equal keys share a rank (1, 2, 2, 4), so a tie carries no order.
fn ranked_by(mut keyed: Vec<(String, f64)>) -> Vec<(String, usize)> {
    keyed.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut out: Vec<(String, usize)> = Vec::with_capacity(keyed.len());
    for (i, (id, k)) in keyed.iter().enumerate() {
        let rank = match (i, out.last()) {
            (0, _) | (_, None) => 1,
            (_, Some((_, r))) if keyed[i - 1].1 == *k => *r,
            _ => i + 1,
        };
        out.push((id.clone(), rank));
    }
    out
}

fn estimate(text: &str) -> usize {
    js::utf16_len(text).div_ceil(4)
}

/// What is sent for a symbol: its file, kind and qualified name, the comment above it and its source lines, with every
/// value the secret scanner recognizes redacted, then cut to MAX_INPUT.
fn symbol_text(s: &SymbolFact, lines: &[&str], language: &str) -> String {
    let qualified = s.id.split_once('#').map_or(s.name.as_str(), |(_, q)| q);
    let doc = doc_comment(lines, s.range.start_line, s.range.end_line, language);
    let from = (s.range.start_line.max(1) as usize - 1).min(lines.len());
    let to = (s.range.end_line.max(0) as usize).clamp(from, lines.len());
    let text = redact_secrets(
        &format!(
            "{}\n{} {qualified}\n{doc}\n{}",
            s.file,
            s.kind,
            lines[from..to].join("\n")
        ),
        &[],
    );
    if js::utf16_len(&text) > MAX_INPUT {
        js::slice_utf16(&text, 0, MAX_INPUT)
    } else {
        text
    }
}

fn fingerprint(label: &str, text: &str) -> String {
    sha256(&format!("{TEXT_POLICY}\n{label}\n{text}"))
}

// ---------------------------------------------------------------- vectors.db

const SCHEMA: &str = "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
CREATE TABLE vectors (
  id TEXT PRIMARY KEY,
  file TEXT NOT NULL,
  -- the content hash of the file the text was read from: the vector is current while the file still has it
  file_hash TEXT NOT NULL,
  -- sha256 of the text policy, provider:model and the text sent
  fingerprint TEXT NOT NULL CHECK (length(fingerprint) = 64),
  -- int8, one byte per dimension
  vec BLOB NOT NULL CHECK (length(vec) BETWEEN 1 AND 8192)
) STRICT, WITHOUT ROWID;
-- the vectors of another model, filled while those of the model in use stay; replaces vectors once complete
CREATE TABLE next (
  id TEXT PRIMARY KEY,
  file TEXT NOT NULL,
  file_hash TEXT NOT NULL,
  fingerprint TEXT NOT NULL CHECK (length(fingerprint) = 64),
  vec BLOB NOT NULL CHECK (length(vec) BETWEEN 1 AND 8192)
) STRICT, WITHOUT ROWID;
PRAGMA user_version = 1;";

fn vectors_path(root: &str) -> String {
    npath::join(&[root, SKIM_DIR, VECTORS_DB])
}

fn sql(e: rusqlite::Error) -> Error {
    Error::Other(format!("{VECTORS_DB}: {e}{}", advice(&e)))
}

/// What to do about a damaged file. It is never replaced by itself: its vectors may have cost money, and a copy of the
/// file may still be good.
fn advice(e: &rusqlite::Error) -> &'static str {
    match e.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            "; .skim/vectors.db is left as it is: put a good copy back, or move it away and run skim embed again, \
             which sends every symbol again"
        }
        _ => "",
    }
}

fn not_ours(path: &str) -> String {
    format!("{path} is not a current skim vectors database: remove it, then run skim embed again")
}

type Object = (String, String, String, Option<String>);

/// The objects of a database as (type, name, table, sql), in a fixed order.
fn layout(db: &Connection) -> rusqlite::Result<Vec<Object>> {
    db.prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect()
}

/// Whether db is the current layout: user_version 1 and exactly the objects SCHEMA makes, compared with a fresh
/// in-memory database, so a file that only bears the version (partial, edited or foreign) is not trusted.
fn is_current(db: &Connection) -> rusqlite::Result<bool> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != 1 {
        return Ok(false);
    }
    let fresh = Connection::open_in_memory()?;
    fresh.execute_batch(SCHEMA)?;
    Ok(layout(db)? == layout(&fresh)?)
}

/// .skim/vectors.db for writing, made on first use; never through a symbolic link.
fn open_write(root: &str) -> Result<Connection> {
    crate::fsx::mkdir_all(Path::new(&npath::join(&[root, SKIM_DIR]))).map_err(Error::Other)?;
    let path = vectors_path(root);
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sql)?;
    db.busy_timeout(Duration::from_secs(10)).map_err(sql)?;
    db.execute_batch("BEGIN IMMEDIATE").map_err(sql)?;
    let made = (|| -> std::result::Result<(), String> {
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let objects: i64 = db
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if version == 0 && objects == 0 {
            db.execute_batch(SCHEMA).map_err(|e| e.to_string())
        } else if is_current(&db).map_err(|e| e.to_string())? {
            Ok(())
        } else {
            Err(not_ours(&path))
        }
    })();
    match made {
        Ok(()) => db.execute_batch("COMMIT").map_err(sql)?,
        Err(m) => {
            let _ = db.execute_batch("ROLLBACK");
            return Err(Error::Other(m));
        }
    }
    Ok(db)
}

struct Stored {
    label: String,
    dims: usize,
    /// id, file, file hash, int8 vector
    rows: Vec<(String, String, String, Vec<u8>)>,
}

fn meta(db: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    db.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

/// .skim/vectors.db read-only, never through a symbolic link; None when there is no file. Nothing is created: the
/// database keeps a rollback journal (no WAL, whose readers make -wal and -shm files), and writers commit in moments.
fn open_read(root: &str) -> std::result::Result<Option<Connection>, String> {
    let path = vectors_path(root);
    if std::fs::symlink_metadata(&path).is_err() {
        return Ok(None);
    }
    let fail = |e: rusqlite::Error| format!("{path} cannot be read ({e}){}", advice(&e));
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(fail)?;
    db.busy_timeout(Duration::from_secs(1)).map_err(fail)?;
    if !is_current(&db).map_err(fail)? {
        return Err(not_ours(&path));
    }
    Ok(Some(db))
}

/// The vectors in use, read-only; None without vectors (no file, or nothing embedded yet).
fn read_vectors(root: &str) -> std::result::Result<Option<Stored>, String> {
    let path = vectors_path(root);
    let fail = |e: rusqlite::Error| format!("{path} cannot be read ({e}){}", advice(&e));
    let Some(db) = open_read(root)? else {
        return Ok(None);
    };
    let (Some(label), Some(dims)) = (
        meta(&db, "model").map_err(fail)?,
        meta(&db, "dims").map_err(fail)?,
    ) else {
        return Ok(None);
    };
    let dims: usize = dims.parse().map_err(|_| not_ours(&path))?;
    let rows = db
        .prepare("SELECT id, file, file_hash, vec FROM vectors")
        .and_then(|mut st| {
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(fail)?;
    Ok(Some(Stored { label, dims, rows }))
}

// ---------------------------------------------------------------- skim embed

struct Item {
    id: String,
    file: String,
    file_hash: String,
    text: String,
    fingerprint: String,
}

/// Which set of vectors.db a run fills: the vectors in use, or the next set of another model that replaces them once
/// it holds every symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Set {
    InUse,
    Next,
}

impl Set {
    fn table(self) -> &'static str {
        match self {
            Set::InUse => "vectors",
            Set::Next => "next",
        }
    }

    fn model_key(self) -> &'static str {
        match self {
            Set::InUse => "model",
            Set::Next => "next_model",
        }
    }

    fn dims_key(self) -> &'static str {
        match self {
            Set::InUse => "dims",
            Set::Next => "next_dims",
        }
    }
}

struct Models {
    in_use: Option<String>,
    next: Option<String>,
}

impl Models {
    fn read(db: &Connection) -> rusqlite::Result<Models> {
        Ok(Models {
            in_use: meta(db, "model")?,
            next: meta(db, "next_model")?,
        })
    }

    /// The set vectors of label go to: the one in use when it is of label or there is none, else the next set.
    fn target(&self, label: &str) -> Set {
        match self.in_use.as_deref() {
            Some(m) if m != label => Set::Next,
            _ => Set::InUse,
        }
    }

    fn of(&self, set: Set) -> Option<&str> {
        match set {
            Set::InUse => self.in_use.as_deref(),
            Set::Next => self.next.as_deref(),
        }
    }
}

/// id -> (file hash, fingerprint) and the dimensions of a set.
type Held = (HashMap<String, (String, String)>, Option<usize>);

fn held(db: &Connection, set: Set) -> rusqlite::Result<Held> {
    let rows = db
        .prepare(&format!(
            "SELECT id, file_hash, fingerprint FROM {}",
            set.table()
        ))?
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<_>>()?;
    let dims = meta(db, set.dims_key())?.and_then(|d| d.parse().ok());
    Ok((rows, dims))
}

fn immediate(db: &Connection) -> Result<Transaction<'_>> {
    Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(sql)
}

/// skim embed: embeds the symbols whose text changed (by fingerprint), within the invocation's caps, in batches of
/// BATCH committed one by one, so an interrupted run keeps what it stored; vectors of symbols that are gone are removed.
/// Another model fills a next set while the vectors in use stay, and replaces them only once it holds every symbol. A
/// dry run reads vectors.db (when there is one) and writes nothing. Takes no lock of the index and never blocks a
/// command without --embed.
pub fn run(session: &Session, e: &Embedder) -> Result<Packet> {
    let label = e.label();
    let store = &session.store;
    let files: HashMap<String, skim_core::model::FileFact> = store
        .list_files()?
        .into_iter()
        .map(|f| (f.path.clone(), f))
        .collect();
    let mut by_file: BTreeMap<String, Vec<SymbolFact>> = BTreeMap::new();
    for s in store.list_symbols(None)? {
        if s.kind != "module" {
            by_file.entry(s.file.clone()).or_default().push(s);
        }
    }
    let concealer = Concealer::new(session)?;
    let (mut items, mut excluded) = (Vec::new(), 0usize);
    for (file, symbols) in &by_file {
        let read = files
            .get(file)
            .filter(|_| quotable(&session.workspace, file).is_ok())
            .and_then(|f| {
                let abs = session.workspace.abs_path(file).ok()?;
                let text = crate::fsx::read_utf8(Path::new(&abs)).ok()?;
                (sha256(&text) == f.content_hash).then_some((text, f))
            });
        let Some((text, f)) = read else {
            excluded += symbols.len();
            continue;
        };
        let lines = concealer.source(file, &text)?;
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        for s in symbols {
            let t = symbol_text(s, &lines, &f.language);
            items.push(Item {
                id: s.id.clone(),
                file: file.clone(),
                file_hash: f.content_hash.clone(),
                fingerprint: fingerprint(&label, &t),
                text: t,
            });
        }
    }

    let ids: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    // what a set holding `stored` lacks: ids gone, items moved with the same text, items to embed
    let plan = |stored: &HashMap<String, (String, String)>| {
        let gone: Vec<String> = stored
            .keys()
            .filter(|id| !ids.contains(id.as_str()))
            .cloned()
            .collect();
        let (mut moved, mut todo) = (Vec::new(), Vec::new());
        for (i, it) in items.iter().enumerate() {
            match stored.get(&it.id) {
                Some((hash, fp)) if *fp == it.fingerprint => {
                    if *hash != it.file_hash {
                        moved.push(i);
                    }
                }
                _ => todo.push(i),
            }
        }
        (gone, moved, todo)
    };

    let (db, set, in_use, mut dims, gone, moved, todo) = if e.dry_run {
        let read = open_read(&session.root).map_err(Error::Other)?;
        let (set, in_use, (stored, dims)) = match &read {
            None => (Set::InUse, None, (HashMap::new(), None)),
            Some(db) => {
                let tx = db.unchecked_transaction().map_err(sql)?;
                let m = Models::read(&tx).map_err(sql)?;
                let set = m.target(&label);
                let h = if m.of(set) == Some(label.as_str()) {
                    held(&tx, set).map_err(sql)?
                } else {
                    (HashMap::new(), None)
                };
                (set, m.in_use, h)
            }
        };
        let (gone, moved, todo) = plan(&stored);
        (None, set, in_use, dims, gone, moved, todo)
    } else {
        let db = open_write(&session.root)?;
        let tx = immediate(&db)?;
        let m = Models::read(&tx).map_err(sql)?;
        let set = m.target(&label);
        if m.of(set) != Some(label.as_str()) {
            tx.execute(&format!("DELETE FROM {}", set.table()), [])
                .map_err(sql)?;
            tx.execute(
                "DELETE FROM meta WHERE key IN (?1, ?2)",
                [set.model_key(), set.dims_key()],
            )
            .map_err(sql)?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                [set.model_key(), label.as_str()],
            )
            .map_err(sql)?;
        }
        let (stored, dims) = held(&tx, set).map_err(sql)?;
        let (gone, moved, todo) = plan(&stored);
        for id in &gone {
            tx.execute(&format!("DELETE FROM {} WHERE id = ?1", set.table()), [id])
                .map_err(sql)?;
        }
        for &i in &moved {
            let it = &items[i];
            tx.execute(
                &format!(
                    "UPDATE {} SET file = ?2, file_hash = ?3 WHERE id = ?1",
                    set.table()
                ),
                params![it.id, it.file, it.file_hash],
            )
            .map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        (Some(db), set, m.in_use, dims, gone, moved, todo)
    };
    let (removed, refreshed) = (gone.len(), moved.len());
    let old = in_use.clone().unwrap_or_default();
    let kept = |n: usize| match set {
        Set::InUse => format!("{n} of {} symbols were stored", todo.len()),
        Set::Next => format!(
            "{n} of {} symbols were stored; the vectors of {old} stay in use",
            todo.len()
        ),
    };

    let mut planned: Vec<&[usize]> = Vec::new();
    let mut tokens = 0usize;
    for chunk in todo.chunks(BATCH) {
        let t: usize = chunk.iter().map(|&i| estimate(&items[i].text)).sum();
        if planned.len() == e.caps.requests || tokens + t > e.caps.tokens {
            break;
        }
        tokens += t;
        planned.push(chunk);
    }
    let remaining = todo.len() - planned.iter().map(|c| c.len()).sum::<usize>();
    let mut embedded = 0usize;
    let mut replaced = false;
    if let Some(db) = &db {
        let changed = |n: usize| {
            Error::Other(format!(
                "another skim embed changed {VECTORS_DB} meanwhile: {}",
                kept(n)
            ))
        };
        for chunk in &planned {
            let inputs: Vec<String> = chunk.iter().map(|&i| items[i].text.clone()).collect();
            let vectors = embed_inputs(e, &inputs, dims).map_err(|err| {
                Error::Other(format!("{err}: {}; run skim embed again", kept(embedded)))
            })?;
            let tx = immediate(db)?;
            let m = Models::read(&tx).map_err(sql)?;
            if m.target(&label) != set || m.of(set) != Some(label.as_str()) {
                return Err(changed(embedded));
            }
            let len = vectors[0].len();
            match meta(&tx, set.dims_key())
                .map_err(sql)?
                .map(|d| d.parse::<usize>())
            {
                Some(Ok(d)) if d == len => {}
                Some(_) => return Err(changed(embedded)),
                None => {
                    tx.execute(
                        "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                        [set.dims_key().to_string(), len.to_string()],
                    )
                    .map_err(sql)?;
                }
            }
            dims = Some(len);
            for (&i, v) in chunk.iter().zip(&vectors) {
                let it = &items[i];
                tx.execute(
                    &format!(
                        "INSERT OR REPLACE INTO {} (id, file, file_hash, fingerprint, vec) VALUES (?1, ?2, ?3, ?4, ?5)",
                        set.table()
                    ),
                    params![it.id, it.file, it.file_hash, it.fingerprint, quantize(v)],
                )
                .map_err(sql)?;
            }
            tx.commit().map_err(sql)?;
            embedded += chunk.len();
        }
        if set == Set::Next && remaining == 0 {
            let tx = immediate(db)?;
            let m = Models::read(&tx).map_err(sql)?;
            if m.target(&label) != set || m.of(set) != Some(label.as_str()) {
                return Err(changed(embedded));
            }
            let (next, _) = held(&tx, Set::Next).map_err(sql)?;
            let whole = next.len() == items.len()
                && items.iter().all(|it| {
                    next.get(&it.id)
                        .is_some_and(|(_, fp)| *fp == it.fingerprint)
                });
            if !whole {
                return Err(changed(embedded));
            }
            tx.execute_batch(
                "DELETE FROM vectors;
                 INSERT INTO vectors (id, file, file_hash, fingerprint, vec)
                   SELECT id, file, file_hash, fingerprint, vec FROM next;
                 DELETE FROM next;
                 DELETE FROM meta WHERE key IN ('model', 'dims');
                 UPDATE meta SET key = 'model' WHERE key = 'next_model';
                 UPDATE meta SET key = 'dims' WHERE key = 'next_dims';",
            )
            .map_err(sql)?;
            tx.commit().map_err(sql)?;
            replaced = true;
        }
    }

    let requests = if e.dry_run { 0 } else { planned.len() };
    let mut caveats = vec![format!(
        "sent: the redacted text (file, name, comment, source lines) of each new or changed symbol to {}",
        e.url()
    )];
    if e.dry_run {
        caveats.push(format!(
            "dry run: nothing was sent or stored; {} request(s) of about {tokens} tokens would be",
            planned.len()
        ));
    }
    if replaced {
        caveats.push(format!("the vectors of {label} replaced those of {old}"));
    } else if set == Set::Next {
        caveats.push(format!(
            "the vectors of {old} stay in use until every symbol has a vector of {label}"
        ));
    }
    if remaining > 0 {
        caveats.push(format!(
            "{remaining} symbol(s) left over --max-requests {} / --max-tokens {}: run skim embed again",
            e.caps.requests, e.caps.tokens
        ));
    }
    if excluded > 0 {
        caveats.push(format!(
            "{excluded} symbol(s) of env files, files outside the repository or files changed since indexing are never sent"
        ));
    }
    let up_to_date = items.len() - todo.len();
    let n = |x: usize| Value::Number(x as f64);
    Ok(Packet {
        title: format!("embed {label}"),
        sections: vec![Section::new(
            "Vectors",
            vec![
                format!(
                    "{} symbols, {up_to_date} up to date ({refreshed} of them moved with their file), {embedded} embedded, {removed} removed",
                    items.len()
                ),
                format!("{requests} request(s), about {tokens} input tokens"),
            ],
        )],
        evidence: vec![],
        caveats,
        next: vec![],
        data: obj(vec![
            ("provider", Value::str(e.provider.name())),
            ("model", Value::str(e.model.clone())),
            ("endpoint", Value::str(e.url())),
            ("dims", dims.map_or(Value::Null, n)),
            (
                "inUse",
                if replaced || (set == Set::InUse && !e.dry_run) {
                    Value::str(label.clone())
                } else {
                    in_use.map_or(Value::Null, Value::str)
                },
            ),
            ("symbols", n(items.len())),
            ("excluded", n(excluded)),
            ("upToDate", n(up_to_date)),
            ("refreshed", n(refreshed)),
            ("embedded", n(embedded)),
            ("removed", n(removed)),
            ("remaining", n(remaining)),
            ("requests", n(requests)),
            ("plannedRequests", n(planned.len())),
            ("tokens", n(tokens)),
            ("dryRun", Value::Bool(e.dry_run)),
            (
                "complete",
                Value::Bool(remaining == 0 && (todo.is_empty() || !e.dry_run)),
            ),
        ]),
    })
}

// ---------------------------------------------------------------- discover --embed

/// The symbols of discover --embed: best first, how many matched, caveats and the data of the ranking.
pub struct Semantic {
    pub hits: Vec<SymbolFact>,
    pub total: usize,
    pub caveats: Vec<String>,
    pub data: Value,
}

/// Symbols under scope (normalized) for a query: the text ranking (Store::ranked_symbols), the cosine of the query's
/// vector to each current vector and the call-graph prior, fused by RRF. Falls back to the text ranking alone, saying
/// why, when there is no current vector, the query holds a secret, it exceeds --max-tokens, in a dry run or when the
/// request fails; one request at most.
pub fn hybrid_symbols(
    store: &Store,
    root: &str,
    query: &str,
    scope: &str,
    e: &Embedder,
    limit: usize,
) -> Result<Semantic> {
    let label = e.label();
    let (lexical, lexical_total) =
        store.ranked_symbols(query, scope, LEXICAL_CANDIDATES.max(limit) as i64)?;
    let lexical_total = lexical_total as usize;
    let in_scope: HashSet<String> = store
        .symbol_names(scope)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let hashes: HashMap<String, String> = store
        .list_files()?
        .into_iter()
        .map(|f| (f.path, f.content_hash))
        .collect();
    let again = format!("run skim embed {}", e.provider.name());
    let (current, dims, why_none) = match read_vectors(root) {
        Ok(None) => (vec![], 0, format!("no vectors yet: {again}")),
        Ok(Some(s)) if s.label != label => (
            vec![],
            0,
            format!("the vectors are of {}, not {label}: {again}", s.label),
        ),
        Ok(Some(s)) => {
            let rows: Vec<(String, Vec<u8>)> = s
                .rows
                .into_iter()
                .filter(|(id, file, hash, v)| {
                    in_scope.contains(id) && hashes.get(file) == Some(hash) && v.len() == s.dims
                })
                .map(|(id, _, _, v)| (id, v))
                .collect();
            (
                rows,
                s.dims,
                format!("no current vector under this scope: {again}"),
            )
        }
        Err(m) => (vec![], 0, m),
    };
    let missing = in_scope.len().saturating_sub(current.len());
    let data = |ranking: &str, requests: usize| {
        obj(vec![
            ("provider", Value::str(e.provider.name())),
            ("model", Value::str(e.model.clone())),
            ("ranking", Value::str(ranking)),
            ("vectors", Value::Number(current.len() as f64)),
            ("missing", Value::Number(missing as f64)),
            ("requests", Value::Number(requests as f64)),
        ])
    };
    let fallback = |why: String| Semantic {
        hits: lexical.iter().take(limit).cloned().collect(),
        total: lexical_total,
        caveats: vec![format!("{why}; ranked by text and call graph only")],
        data: data("text", 0),
    };
    if current.is_empty() {
        return Ok(fallback(why_none));
    }
    if holds_secret(query) {
        return Ok(fallback(
            "the query holds a secret value: nothing was sent".into(),
        ));
    }
    let t = estimate(query);
    if t > e.caps.tokens {
        return Ok(fallback(format!(
            "about {t} input tokens exceed --max-tokens {}: nothing was sent",
            e.caps.tokens
        )));
    }
    if e.dry_run {
        return Ok(fallback(format!(
            "dry run: nothing was sent (1 request of about {t} tokens would be)"
        )));
    }
    let q = match embed_inputs(e, &[query.to_string()], Some(dims)) {
        Ok(mut v) => v.remove(0),
        Err(m) => return Ok(fallback(m)),
    };

    let mut by_vector: Vec<(String, f64)> = current
        .iter()
        .filter_map(|(id, v)| cosine(&q, v).map(|c| (id.clone(), c as f64)))
        .collect();
    by_vector.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    by_vector.truncate(VECTOR_CANDIDATES);
    let text_ranks: Vec<(String, usize)> = lexical
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i + 1))
        .collect();
    let mut union: Vec<String> = lexical.iter().map(|s| s.id.clone()).collect();
    let seen: HashSet<String> = union.iter().cloned().collect();
    union.extend(
        by_vector
            .iter()
            .map(|(id, _)| id.clone())
            .filter(|id| !seen.contains(id)),
    );
    let priors = store.symbol_priors(&union)?;
    let graph_ranks = ranked_by(
        union
            .iter()
            .map(|id| (id.clone(), priors.get(id).copied().unwrap_or(0.0)))
            .collect(),
    );
    let fused = rrf(&[text_ranks, ranked_by(by_vector), graph_ranks]);
    let top: Vec<String> = fused.iter().take(limit).map(|(id, _)| id.clone()).collect();
    let mut facts: HashMap<String, SymbolFact> = store
        .symbols_with_ids(&top)?
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect();
    let mut caveats = vec![format!(
        "the query was sent to {}; symbols ranked by text, meaning ({label}) and call graph",
        e.url()
    )];
    if missing > 0 {
        caveats.push(format!(
            "{missing} of {} symbols under scope have no current vector (new or changed since skim embed): they rank by text and call graph only",
            in_scope.len()
        ));
    }
    Ok(Semantic {
        hits: top.iter().filter_map(|id| facts.remove(id)).collect(),
        total: lexical_total.max(union.len()),
        caveats,
        data: data("hybrid", 1),
    })
}

#[cfg(test)]
mod tests;
