//! The SQLite index (src/store/db.ts): schema v1, identical DDL, upserts keyed like the reference, and the reads
//! callers rely on in the reference's row order.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, ffi, params};

use crate::lang::syntax::{FUNCTION_VALUE, UNKNOWN_MEMBER};
use crate::{fsx, npath};
use skim_core::js::{self, Value};
use skim_core::model::*;

pub const SKIM_DIR: &str = ".skim";
pub const SCHEMA_VERSION: i64 = 1;
pub const DDL: &str = include_str!("schema.sql");

/// Leaves out a call on a receiver of unknown type when nothing of the project that can be called on a value has its
/// name: it is external, which the file of the call alone does not show. A Go field counts unless its type is one that
/// cannot be called.
const MAY_BE_OURS: &str = "(prov_detail <> 'no member of that name is known for the receiver' OR EXISTS (
    SELECT 1 FROM symbols s JOIN files f ON f.path = s.file
    WHERE s.name = substr(edges.to_id, 12)
      AND f.language = (SELECT language FROM files WHERE path = edges.prov_file)
      AND CASE WHEN f.language <> 'go' THEN s.kind <> 'module'
          WHEN s.kind = 'field' THEN substr(s.signature, instr(s.signature, ' ') + 1) NOT GLOB '[[*]*'
            AND s.signature NOT LIKE '% map[%' AND s.signature NOT LIKE '% chan %'
            AND substr(s.signature, instr(s.signature, ' ') + 1) NOT IN ('any', 'bool', 'byte', 'error', 'float32',
              'float64', 'int', 'int8', 'int16', 'int32', 'int64', 'rune', 'string', 'uint', 'uint8', 'uint16',
              'uint32', 'uint64', 'uintptr')
          ELSE s.kind = 'method' END))";

/// Fact table names in dump order.
pub const TABLES: &[&str] = &[
    "projects",
    "files",
    "symbols",
    "edges",
    "refs",
    "effects",
    "entry_points",
    "services",
    "components",
    "routes",
    "findings",
    "verdicts",
];
/// Every table of the schema: the fact tables, the stat cache, the check cache and the symbol search indexes.
pub const SCHEMA_TABLES: &[&str] = &[
    "projects",
    "files",
    "symbols",
    "edges",
    "refs",
    "effects",
    "entry_points",
    "services",
    "components",
    "routes",
    "findings",
    "verdicts",
    "meta",
    "file_stats",
    "other_files",
    "check_cache",
    "symbol_search",
    "symbol_text",
    "symbol_rank",
];

/// How many of the best text matches a ranked search orders by relevance and prior.
const TEXT_CANDIDATES: i64 = 200;
/// BM25 weights of the symbol_text columns: name, scope, signature, doc.
const TEXT_WEIGHTS: &str = "10.0, 1.0, 1.0, 5.0";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    NotOurs(String),
    /// Another process kept the index locked for longer than a connection waits.
    #[error(
        "another skim is indexing this project and did not finish in time: wait until it is done, or end it if it \
         hangs, then run this again"
    )]
    Busy,
    /// Damage that SQLite tells in other words, such as "vtable constructor failed": the words
    /// reports_damage knows go first, as they are what is left of the error once it is text.
    #[error("database disk image is malformed ({0})")]
    Damaged(rusqlite::Error),
    /// A stored value that is not of the type skim writes: changed bytes that leave the structure of the file valid.
    #[error(
        "an index under .skim holds a value that skim did not write ({0}): move .skim/skim.db away together with \
         skim.db-wal, skim.db-shm and any base-*.db and head-*.db there, then run skim index"
    )]
    Garbled(rusqlite::Error),
    #[error("{0}")]
    Sqlite(rusqlite::Error),
    #[error("{0}")]
    Io(String),
    /// A failure of the work a transaction wraps (the message the caller reports).
    #[error("{0}")]
    Failed(String),
}

/// SQLite's own words for SQLITE_CORRUPT.
const MALFORMED: &str = "database disk image is malformed";

static DAMAGE_REPORTS: AtomicU64 = AtomicU64::new(0);

/// How often SQLite has reported damage of an index to this process. The words of an error alone do not show that: they
/// may quote an argument, a file name or a source text.
pub fn damage_reports() -> u64 {
    DAMAGE_REPORTS.load(Ordering::Relaxed)
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::Error::{FromSqlConversionFailure, InvalidColumnType, Utf8Error};
        if matches!(
            e,
            FromSqlConversionFailure(..) | InvalidColumnType(..) | Utf8Error(..)
        ) {
            return StoreError::Garbled(e);
        }
        let words = e.to_string();
        let damage = e.sqlite_error().is_some_and(|f| match f.code {
            ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => true,
            // a search index that lost its settings: FTS5 gives it no code of its own
            ErrorCode::Unknown => words.starts_with("invalid fts5 file format"),
            _ => false,
        });
        if damage {
            DAMAGE_REPORTS.fetch_add(1, Ordering::Relaxed);
            if !reports_damage(&words) {
                return StoreError::Damaged(e);
            }
        }
        match e.sqlite_error() {
            // a snapshot that a later commit made stale is no lock: waiting would not help
            Some(f)
                if f.code == ErrorCode::DatabaseBusy
                    && f.extended_code.get() != ffi::SQLITE_BUSY_SNAPSHOT =>
            {
                StoreError::Busy
            }
            _ => StoreError::Sqlite(e),
        }
    }
}

impl From<String> for StoreError {
    fn from(m: String) -> Self {
        StoreError::Failed(m)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What the indexer last saw of a file on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct FileStat {
    pub path: String,
    pub size: f64,
    pub mtime_ms: f64,
    pub ctime_ms: f64,
    pub ino: i64,
    pub checked_ms: f64,
    pub deps_key: String,
    pub deps: Vec<String>,
    /// What other files can see of this one; see schema.sql.
    pub interface_hash: String,
    /// Hash of what the file's facts were extracted from; see schema.sql.
    pub facts_key: String,
}

/// What the indexer last saw of a file it does not index; see schema.sql.
#[derive(Clone, Debug, PartialEq)]
pub struct OtherFile {
    pub path: String,
    pub size: f64,
    pub mtime_ms: f64,
    pub ctime_ms: f64,
    pub ino: i64,
    pub checked_ms: f64,
    /// When it was last read.
    pub secrets: bool,
    pub unread: bool,
}

/// A reference or a non-import edge reduced to what a use of its target needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    /// "ref" or "edge"
    pub source: String,
    pub from_id: String,
    pub to_id: String,
    pub kind: String,
    pub file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckCacheRow {
    pub file: String,
    pub input_hash: String,
    pub results: String,
}

pub const CHECK_PHASES: &[&str] = &["taint", "pattern", "scan"];

const PROV_COLS: &str =
    "prov_source, prov_file, prov_start_line, prov_end_line, prov_confidence, prov_detail";
const PROV_SET: &str = "prov_source = excluded.prov_source, prov_file = excluded.prov_file, prov_start_line = excluded.prov_start_line, \
prov_end_line = excluded.prov_end_line, prov_confidence = excluded.prov_confidence, prov_detail = excluded.prov_detail";

const SYMBOL_ORDER: &str = "ORDER BY file, start_line, start_col, id";
const EDGE_ORDER: &str = "ORDER BY from_id, to_id, kind, prov_start_line";
const REF_ORDER: &str = "ORDER BY prov_file, start_line, start_col, to_id";
const EFFECT_ORDER: &str = "ORDER BY symbol_id, start_line, start_col, kind, target, operation";
const ENTRY_ORDER: &str = "ORDER BY symbol_id, kind, detail, prov_file";
/// Each entry point once: of the files that register it, the one with the last path.
const ENTRY_ONCE: &str = "NOT EXISTS (SELECT 1 FROM entry_points later WHERE later.symbol_id = entry_points.symbol_id
    AND later.kind = entry_points.kind AND later.detail = entry_points.detail AND later.prov_file > entry_points.prov_file)";
const ROUTE_ORDER: &str = "ORDER BY service, method, path, prov_file, prov_start_line";
const EDGE_KIND_SLOTS: usize = 5;

fn dump_order(table: &str) -> String {
    match table {
        "projects" | "services" => "ORDER BY name".into(),
        "files" => "ORDER BY path".into(),
        "symbols" | "findings" => "ORDER BY id".into(),
        "edges" => EDGE_ORDER.into(),
        "refs" => REF_ORDER.into(),
        "effects" => EFFECT_ORDER.into(),
        "entry_points" => ENTRY_ORDER.into(),
        "components" => "ORDER BY service".into(),
        "routes" => ROUTE_ORDER.into(),
        "verdicts" => "ORDER BY finding_id".into(),
        _ => String::new(),
    }
}

const SCOPE_FILTER: &str = "(:scope = '' OR s.file = :scope OR s.file GLOB :scopeGlob)";
/// Rows of symbol_search whose name starts with :prefix or whose id contains :infix (trigram GLOBs).
const LEXICAL_ROWIDS: &str = "SELECT rowid FROM symbol_search WHERE name GLOB :prefix UNION SELECT rowid FROM symbol_search WHERE id GLOB :infix";

/// text as a literal inside a GLOB pattern.
pub fn glob_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '*' | '?' | '[') {
            out.push('[');
            out.push(c);
            out.push(']');
        } else {
            out.push(c);
        }
    }
    out
}

fn scope_glob(scope: &str) -> String {
    format!("{}/*", glob_literal(scope))
}

/// Provenance columns are the six after a table's own ones, read by position (a by-name lookup scans the columns).
fn prov(r: &Row, at: usize) -> rusqlite::Result<Provenance> {
    Ok(Provenance {
        source: r.get(at)?,
        file: r.get(at + 1)?,
        start_line: r.get(at + 2)?,
        end_line: r.get(at + 3)?,
        confidence: r.get(at + 4)?,
        detail: r.get(at + 5)?,
    })
}

/// Items of a comma-joined list; a comma inside parentheses belongs to its item (the key "unique(a,b)" of a table).
fn split_list(s: String) -> Vec<String> {
    let mut out = Vec::new();
    let (mut depth, mut from) = (0usize, 0);
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(s[from..i].to_string());
                from = i + 1;
            }
            _ => {}
        }
    }
    if !s.is_empty() {
        out.push(s[from..].to_string());
    }
    out
}

fn to_symbol(r: &Row) -> rusqlite::Result<SymbolFact> {
    Ok(SymbolFact {
        id: r.get(0)?,
        kind: r.get(1)?,
        name: r.get(2)?,
        file: r.get(3)?,
        range: Range {
            start_line: r.get(4)?,
            start_col: r.get(5)?,
            end_line: r.get(6)?,
            end_col: r.get(7)?,
        },
        exported: r.get::<_, i64>(8)? == 1,
        signature: r.get(9)?,
        body_hash: r.get(10)?,
        decorators: split_list(r.get(11)?),
        concealed: r.get(12)?,
    })
}

fn to_edge(r: &Row) -> rusqlite::Result<EdgeFact> {
    let kind: String = r.get(2)?;
    let dependency_types = if kind == "imports" {
        Some(split_list(r.get(3)?))
    } else {
        None
    };
    Ok(EdgeFact {
        from_id: r.get(0)?,
        to_id: r.get(1)?,
        kind,
        dependency_types,
        provenance: prov(r, 4)?,
    })
}

fn to_ref(r: &Row) -> rusqlite::Result<RefFact> {
    Ok(RefFact {
        from_id: r.get(0)?,
        to_id: r.get(1)?,
        kind: r.get(2)?,
        range: Range {
            start_line: r.get(3)?,
            start_col: r.get(4)?,
            end_line: r.get(5)?,
            end_col: r.get(6)?,
        },
        provenance: prov(r, 7)?,
    })
}

fn to_effect(r: &Row) -> rusqlite::Result<EffectFact> {
    Ok(EffectFact {
        symbol_id: r.get(0)?,
        kind: r.get(1)?,
        target: r.get(2)?,
        operation: r.get(3)?,
        idempotent: r.get::<_, i64>(4)? == 1,
        columns: split_list(r.get(5)?),
        call_site: Range {
            start_line: r.get(6)?,
            start_col: r.get(7)?,
            end_line: r.get(8)?,
            end_col: r.get(9)?,
        },
        provenance: prov(r, 10)?,
    })
}

fn to_entry(r: &Row) -> rusqlite::Result<EntryPointFact> {
    Ok(EntryPointFact {
        symbol_id: r.get(0)?,
        kind: r.get(1)?,
        retryable: r.get::<_, i64>(2)? == 1,
        detail: r.get(3)?,
        provenance: prov(r, 4)?,
    })
}

fn to_route(r: &Row) -> rusqlite::Result<RouteFact> {
    Ok(RouteFact {
        service: r.get(0)?,
        method: r.get(1)?,
        path: r.get(2)?,
        handler_id: r.get(3)?,
        api: r.get(4)?,
        deprecated: r.get::<_, i64>(5)? == 1,
        schema_hash: r.get(6)?,
        provenance: prov(r, 7)?,
    })
}

fn to_file(r: &Row) -> rusqlite::Result<FileFact> {
    Ok(FileFact {
        path: r.get(0)?,
        project: r.get(1)?,
        language: r.get(2)?,
        content_hash: r.get(3)?,
        merkle_hash: r.get(4)?,
        secrets: r.get::<_, i64>(5)? == 1,
        concealed: r.get::<_, i64>(6)? == 1,
    })
}

fn json_strings(s: &str) -> Vec<String> {
    js::parse_json(s)
        .ok()
        .and_then(|v| {
            v.as_array().map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default()
}

fn json_array(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| js::quote(s))
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// A column value as bun:sqlite returned it: INTEGER and REAL both as a JS number, TEXT as a string.
fn cell(v: ValueRef) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Number(i as f64),
        ValueRef::Real(f) => Value::Number(f),
        ValueRef::Text(t) => Value::String(js::utf8_lossy(t)),
        ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
    }
}

pub struct Store {
    pub db: Connection,
    tx_depth: Cell<u32>,
    shared: RefCell<Shared>,
}

/// Whole-table reads the check phases each repeat, kept until the connection changes a row (total_changes counts
/// every write, cascades and triggers included, rolled back or not) or another connection commits (data_version).
#[derive(Default)]
struct Shared {
    changes: (u64, i64),
    files: Option<Arc<Vec<FileFact>>>,
    symbols: Option<Arc<Vec<SymbolFact>>>,
    imports: Option<Arc<Vec<EdgeFact>>>,
}

/// How long a read-only connection waits on a locked database before failing with SQLITE_BUSY.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a connection that writes waits for another writer: several times what writing a large index takes (3 to 6 s
/// for 97 MB on a loaded machine), and less than the minute after which MCP clients give a call up.
const WRITE_WAIT: Duration = Duration::from_secs(30);
/// How long a process waits for another one that replaces a damaged index: a whole index run, not only its writing.
const REPAIR_WAIT: Duration = Duration::from_secs(120);
/// A wait shorter than this is not worth a line on stderr.
const QUIET_WAIT: Duration = Duration::from_secs(2);

/// Tries again until limit has passed since the first attempt, saying once that it waits.
fn patience(limit: Duration) -> impl FnMut(i32) -> bool + Send + 'static {
    let mut since = Instant::now();
    let mut told = false;
    move |attempt| {
        if attempt == 0 {
            since = Instant::now();
            told = false;
        }
        let waited = since.elapsed();
        if waited >= limit {
            return false;
        }
        if waited >= QUIET_WAIT && !told {
            told = true;
            say(&format!(
                "waiting for another skim that is indexing this project (at most {} s)",
                limit.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(1 << attempt.clamp(0, 6)));
        true
    }
}

/// Gives a database its write-ahead log and says what it is. A database that is not ours stays as it is. SQLite does not
/// wait by itself while another process writes to a file without a log, so this tries again for at most limit; the file
/// is looked at anew each time, as that process may have made anything of it.
fn use_log(db: &mut Connection, path: &str, limit: Duration) -> Result<Schema> {
    let mut wait = patience(limit);
    let mut attempt = 0;
    loop {
        let schema = schema_of(db)?;
        if schema == Schema::Foreign {
            return Err(not_ours(path, &schema));
        }
        // where SQLite would wait, that would add to the limit
        db.busy_handler(None::<fn(i32) -> bool>)?;
        let set = db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()));
        db.busy_handler(Some(patience(WRITE_WAIT)))?;
        match set.map_err(StoreError::from) {
            Ok(()) => return Ok(schema),
            Err(StoreError::Busy) if wait(attempt) => attempt += 1,
            Err(e) => return Err(e),
        }
    }
}

fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "skim: {line}");
}

impl Store {
    fn new(mut db: Connection, path: &str) -> Result<Store> {
        db.busy_handler(Some(patience(WRITE_WAIT)))?;
        // what is deleted leaves no bytes in the file: a replaced fact may hold a value that is a secret by now
        db.execute_batch("PRAGMA secure_delete = ON; PRAGMA journal_size_limit = 0")?;
        let schema = use_log(&mut db, path, WRITE_WAIT)?;
        if schema != Schema::Current {
            make_schema(&db, path)?;
        }
        db.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA temp_store = MEMORY; PRAGMA cache_size = -131072; PRAGMA mmap_size = 536870912; PRAGMA foreign_keys = ON;")?;
        Ok(Store {
            db,
            tx_depth: Cell::new(0),
            shared: RefCell::new(Shared::default()),
        })
    }

    /// A read-only connection to the same index file, for phases that run beside others; None for an in-memory
    /// index, which one connection owns.
    pub fn reader(&self) -> Result<Option<Store>> {
        let Some(path) = self.db.path().filter(|p| !p.is_empty()) else {
            return Ok(None);
        };
        let db = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
                | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(BUSY_TIMEOUT)?;
        db.execute_batch("PRAGMA cache_size = -131072; PRAGMA mmap_size = 536870912;")?;
        Ok(Some(Store {
            db,
            tx_depth: Cell::new(0),
            shared: RefCell::new(Shared::default()),
        }))
    }

    /// Drops the whole-table reads kept for the readers of an unchanged index; the next read makes them again.
    pub fn release_caches(&self) {
        *self.shared.borrow_mut() = Shared::default();
    }

    /// Ends a transaction a panic left open, so the connection serves the next request from a clean state.
    pub fn abandon_transaction(&self) {
        self.tx_depth.set(0);
        let _ = self.db.execute_batch("ROLLBACK");
    }

    /// Runs read for the shared table of pick, or returns what it read since the last change.
    fn shared_read<T>(
        &self,
        pick: impl Fn(&mut Shared) -> &mut Option<Arc<Vec<T>>>,
        read: impl FnOnce() -> Result<Vec<T>>,
    ) -> Result<Arc<Vec<T>>> {
        let changes = (self.db.total_changes(), self.data_version()?);
        let mut shared = self.shared.borrow_mut();
        if shared.changes != changes {
            *shared = Shared {
                changes,
                ..Shared::default()
            };
        }
        if let Some(v) = pick(&mut shared) {
            return Ok(v.clone());
        }
        let v = Arc::new(read()?);
        *pick(&mut shared) = Some(v.clone());
        Ok(v)
    }

    /// list_files, shared between the readers of one unchanged index.
    pub fn files(&self) -> Result<Arc<Vec<FileFact>>> {
        self.shared_read(|s| &mut s.files, || self.list_files())
    }

    /// list_symbols(None), shared between the readers of one unchanged index.
    pub fn symbols(&self) -> Result<Arc<Vec<SymbolFact>>> {
        self.shared_read(|s| &mut s.symbols, || self.list_symbols(None))
    }

    /// list_edges(Some("imports")), shared between the readers of one unchanged index.
    pub fn import_facts(&self) -> Result<Arc<Vec<EdgeFact>>> {
        self.shared_read(|s| &mut s.imports, || self.list_edges(Some("imports")))
    }

    /// Runs f in one transaction (a savepoint when nested); rolls back when it fails. The write lock is taken at the
    /// first write, so a transaction that only reads never takes it: a consistent snapshot of the index.
    pub fn transaction<T, E: From<StoreError>>(
        &self,
        f: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        self.run_transaction("BEGIN", f)
    }

    /// Like transaction, taking the write lock at once: what f reads is what no other connection can change before
    /// it commits.
    pub fn write_transaction<T, E: From<StoreError>>(
        &self,
        f: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        self.run_transaction("BEGIN IMMEDIATE", f)
    }

    fn run_transaction<T, E: From<StoreError>>(
        &self,
        begin_outer: &str,
        f: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let depth = self.tx_depth.get();
        let name = format!("skim_{depth}");
        let begin = if depth == 0 {
            begin_outer.to_string()
        } else {
            format!("SAVEPOINT {name}")
        };
        self.db
            .execute_batch(&begin)
            .map_err(|e| E::from(e.into()))?;
        self.tx_depth.set(depth + 1);
        let r = f();
        self.tx_depth.set(depth);
        match r {
            Ok(v) => {
                let commit = if depth == 0 {
                    "COMMIT".to_string()
                } else {
                    format!("RELEASE {name}")
                };
                if let Err(e) = self.db.execute_batch(&commit) {
                    if depth == 0 {
                        let _ = self.db.execute_batch("ROLLBACK");
                    }
                    return Err(E::from(e.into()));
                }
                Ok(v)
            }
            Err(e) => {
                let rollback = if depth == 0 {
                    "ROLLBACK".to_string()
                } else {
                    format!("ROLLBACK TO {name}; RELEASE {name}")
                };
                let _ = self.db.execute_batch(&rollback);
                Err(e)
            }
        }
    }

    /// Changes whenever another connection commits to the index file: a plan made at one value is stale at another.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?)
    }

    /// Checks foreign keys when the current transaction commits instead of at each statement.
    pub fn defer_foreign_keys(&self) -> Result<()> {
        self.db.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        Ok(())
    }

    /// Row counts of every fact table, in TABLES order.
    pub fn counts(&self) -> Result<Vec<(&'static str, i64)>> {
        TABLES
            .iter()
            .map(|t| {
                Ok((
                    *t,
                    self.db
                        .query_row(&format!("SELECT count(*) AS n FROM {t}"), [], |r| r.get(0))?,
                ))
            })
            .collect()
    }

    pub fn count(&self, table: &str) -> Result<i64> {
        Ok(self
            .db
            .query_row(&format!("SELECT count(*) AS n FROM {table}"), [], |r| {
                r.get(0)
            })?)
    }

    pub fn upsert_project(&self, p: &ProjectFact) -> Result<()> {
        self.db
            .prepare_cached("INSERT INTO projects (name, path) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET path = excluded.path")?
            .execute(params![p.name, p.path])?;
        Ok(())
    }

    /// Removes a project; its files cascade, and their facts cascade from them.
    pub fn delete_project(&self, name: &str) -> Result<()> {
        for f in self.list_files()?.into_iter().filter(|f| f.project == name) {
            self.delete_facts_for_file(&f.path)?;
        }
        self.db
            .prepare_cached("DELETE FROM projects WHERE name = ?1")?
            .execute([name])?;
        Ok(())
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectFact>> {
        let mut st = self
            .db
            .prepare_cached("SELECT name, path FROM projects ORDER BY name")?;
        let rows = st.query_map([], |r| {
            Ok(ProjectFact {
                name: r.get(0)?,
                path: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn upsert_file(&self, f: &FileFact) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO files (path, project, language, content_hash, merkle_hash, secrets, concealed) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (path) DO UPDATE SET project = excluded.project, language = excluded.language,
           content_hash = excluded.content_hash, merkle_hash = excluded.merkle_hash, secrets = excluded.secrets,
           concealed = excluded.concealed",
            )?
            .execute(params![f.path, f.project, f.language, f.content_hash, f.merkle_hash, i64::from(f.secrets), i64::from(f.concealed)])?;
        Ok(())
    }

    /// Writes symbols, each with the doc comment its search row indexes (search::doc_comment; never stored readably).
    /// The search rows follow all the symbols: an FTS5 table flushes its pending terms at every statement journal,
    /// which interleaving them with the symbols' upserts would open once per symbol.
    pub fn upsert_symbols(&self, symbols: &[(&SymbolFact, &str)]) -> Result<()> {
        let mut rowids = Vec::with_capacity(symbols.len());
        let mut st = self.db.prepare_cached(
            "INSERT INTO symbols (id, kind, name, file, start_line, start_col, end_line, end_col, exported, signature, body_hash, decorators, concealed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, name = excluded.name, file = excluded.file,
           start_line = excluded.start_line, start_col = excluded.start_col, end_line = excluded.end_line,
           end_col = excluded.end_col, exported = excluded.exported, signature = excluded.signature,
           body_hash = excluded.body_hash, decorators = excluded.decorators, concealed = excluded.concealed
         RETURNING rowid",
        )?;
        for (s, _) in symbols {
            rowids.push(st.query_row(
                params![
                    s.id,
                    s.kind,
                    s.name,
                    s.file,
                    s.range.start_line,
                    s.range.start_col,
                    s.range.end_line,
                    s.range.end_col,
                    i64::from(s.exported),
                    s.signature,
                    s.body_hash,
                    s.decorators.join(","),
                    s.concealed
                ],
                |r| r.get::<_, i64>(0),
            )?);
        }
        let mut st = self.db.prepare_cached(
            "INSERT OR REPLACE INTO symbol_search (rowid, name, id) VALUES (?1, ?2, ?3)",
        )?;
        for ((s, _), rowid) in symbols.iter().zip(&rowids) {
            st.execute(params![rowid, js::to_lower(&s.name), js::to_lower(&s.id)])?;
        }
        let mut st = self.db.prepare_cached(
            "INSERT OR REPLACE INTO symbol_text (rowid, name, scope, signature, doc) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for ((s, doc), rowid) in symbols.iter().zip(&rowids) {
            let [name, scope, signature, doc] =
                search::text_row(&s.id, &s.name, &s.file, &s.signature, doc);
            st.execute(params![rowid, name, scope, signature, doc])?;
        }
        Ok(())
    }

    /// Rewrites the prior of every symbol other than modules that differs from search::priors over the stored calls and
    /// instantiates edges (inside the caller's transaction); rows of deleted symbols cascade away with them.
    pub fn rank_symbols(&self) -> Result<()> {
        let stored: Vec<(String, Option<f64>)> = self
            .db
            .prepare_cached("SELECT s.id, r.prior FROM symbols s LEFT JOIN symbol_rank r ON r.id = s.id WHERE s.kind <> 'module' ORDER BY s.id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let index: std::collections::HashMap<&str, usize> = stored
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (id.as_str(), i))
            .collect();
        let mut edges = Vec::new();
        // +kind: calls are most edges, so scanning the primary key beats looking each one up through edges_kind;
        // search::priors drops duplicates and self-loops, which keeps SQLite from sorting every edge for DISTINCT
        let mut st = self.db.prepare_cached(
            "SELECT from_id, to_id FROM edges WHERE +kind IN ('calls', 'instantiates')",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let text = |i| r.get_ref(i).map(|v| v.as_str().unwrap_or_default());
            if let (Some(&f), Some(&t)) = (index.get(text(0)?), index.get(text(1)?)) {
                edges.push((f, t));
            }
        }
        let priors = search::priors(stored.len(), &edges);
        let mut write = self.db.prepare_cached(
            "INSERT INTO symbol_rank (id, prior) VALUES (?1, ?2) ON CONFLICT (id) DO UPDATE SET prior = excluded.prior",
        )?;
        for ((id, old), prior) in stored.iter().zip(priors) {
            if *old != Some(prior) {
                write.execute(params![id, prior])?;
            }
        }
        Ok(())
    }

    fn limited(
        &self,
        sql: &str,
        p: &[(&str, &dyn rusqlite::ToSql)],
    ) -> Result<(Vec<SymbolFact>, i64)> {
        let mut st = self.db.prepare_cached(sql)?;
        let mut total = 0;
        let rows = st.query_map(p, |r| {
            let t: i64 = r.get("total")?;
            Ok((to_symbol(r)?, t))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (s, t) = row?;
            total = t;
            out.push(s);
        }
        Ok((out, total))
    }

    /// Symbols other than modules under scope whose lowercased name starts with q or whose lowercased id contains q.
    pub fn search_symbols(
        &self,
        q: &str,
        scope: &str,
        limit: i64,
    ) -> Result<(Vec<SymbolFact>, i64)> {
        let prefix = format!("{}*", glob_literal(q));
        let infix = format!("*{}*", glob_literal(q));
        let sg = scope_glob(scope);
        let limit = limit.max(1);
        self.limited(
            &format!(
                "SELECT s.*, count(*) OVER () AS total FROM symbols s JOIN symbol_search ss ON ss.rowid = s.rowid
           WHERE s.rowid IN ({LEXICAL_ROWIDS})
             AND s.kind <> 'module' AND {SCOPE_FILTER}
           ORDER BY CASE WHEN ss.name = :q THEN 0 WHEN ss.name GLOB :prefix THEN 1 ELSE 2 END, s.id LIMIT :limit"
            ),
            &[(":q", &q), (":prefix", &prefix), (":infix", &infix), (":scope", &scope), (":scopeGlob", &sg), (":limit", &limit)],
        )
    }

    /// Ranked search of the symbols other than modules under scope: the search_symbols matches of the lowercased query
    /// first, in their tiers by prior (highest first), then the symbols any word of the query matches by name, scope,
    /// signature or doc, the TEXT_CANDIDATES most relevant by BM25 ordered by relevance plus prior; ties by id. The
    /// best limit and how many match in all. Each match is read once by rowid; only the shown symbols are read whole.
    pub fn ranked_symbols(
        &self,
        query: &str,
        scope: &str,
        limit: i64,
    ) -> Result<(Vec<SymbolFact>, i64)> {
        let limit = limit.max(1) as usize;
        let q = js::to_lower(query);
        let prefix = format!("{}*", glob_literal(&q));
        let infix = format!("*{}*", glob_literal(&q));
        let sg = scope_glob(scope);
        // tier of each name-prefix match: 0 exact, 1 prefix; an id-substring-only match is tier 2
        let mut tiers = std::collections::HashMap::new();
        let mut st = self
            .db
            .prepare_cached("SELECT rowid, name = ?2 FROM symbol_search WHERE name GLOB ?1")?;
        let mut rows = st.query(params![prefix, q])?;
        while let Some(r) = rows.next()? {
            tiers.insert(
                r.get::<_, i64>(0)?,
                if r.get::<_, bool>(1)? { 0u8 } else { 1 },
            );
        }
        let mut st = self.db.prepare_cached(&format!(
            "SELECT s.rowid, s.id, coalesce(r.prior, 0) FROM symbols s LEFT JOIN symbol_rank r ON r.id = s.id
           WHERE s.rowid IN ({LEXICAL_ROWIDS}) AND s.kind <> 'module' AND {SCOPE_FILTER}"
        ))?;
        let mut lexical: Vec<(u8, f64, String, i64)> = st
            .query_map(
                &[
                    (":prefix", &prefix as &dyn rusqlite::ToSql),
                    (":infix", &infix),
                    (":scope", &scope),
                    (":scopeGlob", &sg),
                ],
                |r| {
                    let rowid: i64 = r.get(0)?;
                    Ok((
                        *tiers.get(&rowid).unwrap_or(&2),
                        r.get(2)?,
                        r.get(1)?,
                        rowid,
                    ))
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        let lexical_total = lexical.len() as i64;
        let lexical_rows: std::collections::HashSet<i64> = lexical.iter().map(|l| l.3).collect();
        let order = |a: &(u8, f64, String, i64), b: &(u8, f64, String, i64)| {
            a.0.cmp(&b.0)
                .then(b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        };
        if lexical.len() > limit {
            lexical.select_nth_unstable_by(limit, order);
            lexical.truncate(limit);
        }
        lexical.sort_by(order);
        let mut found = self.ranked_rows(lexical.iter().map(|l| l.3))?;
        let mut out: Vec<SymbolFact> = lexical
            .iter()
            .filter_map(|l| found.remove(&l.3).map(|(s, _)| s))
            .collect();
        let Some(expression) = search::match_expression(query) else {
            return Ok((out, lexical_total));
        };
        let mut st = self.db.prepare_cached(&format!(
            "SELECT symbol_text.rowid, s.id, bm25(symbol_text, {TEXT_WEIGHTS}) FROM symbol_text JOIN symbols s ON s.rowid = symbol_text.rowid
           WHERE symbol_text MATCH :expression AND s.kind <> 'module' AND {SCOPE_FILTER}"
        ))?;
        let mut text: Vec<(f64, String, i64)> = Vec::new();
        let mut rows = st.query(&[
            (":expression", &expression as &dyn rusqlite::ToSql),
            (":scope", &scope),
            (":scopeGlob", &sg),
        ])?;
        while let Some(r) = rows.next()? {
            let rowid: i64 = r.get(0)?;
            if !lexical_rows.contains(&rowid) {
                text.push((r.get(2)?, r.get(1)?, rowid));
            }
        }
        let text_total = text.len() as i64;
        let room = limit.saturating_sub(out.len());
        if room > 0 && !text.is_empty() {
            let relevance = |a: &(f64, String, i64), b: &(f64, String, i64)| {
                a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1))
            };
            let candidates = TEXT_CANDIDATES as usize;
            if text.len() > candidates {
                text.select_nth_unstable_by(candidates, relevance);
                text.truncate(candidates);
            }
            let mut found = self.ranked_rows(text.iter().map(|t| t.2))?;
            let mut scored: Vec<(SymbolFact, f64)> = text
                .iter()
                .filter_map(|t| found.remove(&t.2).map(|(s, prior)| (s, -t.0 + prior)))
                .collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
            out.extend(scored.into_iter().take(room).map(|(s, _)| s));
        }
        Ok((out, lexical_total + text_total))
    }

    /// The symbols with rowids, each with its prior, by rowid.
    fn ranked_rows(
        &self,
        rowids: impl Iterator<Item = i64>,
    ) -> Result<std::collections::HashMap<i64, (SymbolFact, f64)>> {
        let list = format!(
            "[{}]",
            rowids.map(|r| r.to_string()).collect::<Vec<_>>().join(",")
        );
        let mut st = self.db.prepare_cached(
            "SELECT s.*, s.rowid AS rid, coalesce(r.prior, 0) AS prior FROM symbols s LEFT JOIN symbol_rank r ON r.id = s.id
           WHERE s.rowid IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = st.query_map([list], |r| {
            Ok((r.get("rid")?, (to_symbol(r)?, r.get("prior")?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Symbols other than modules under scope whose name or qualified name is exactly name, by prior (highest first)
    /// then id.
    pub fn symbols_named(
        &self,
        name: &str,
        scope: &str,
        limit: i64,
    ) -> Result<(Vec<SymbolFact>, i64)> {
        let qualified = format!("*#{}", glob_literal(&js::to_lower(name)));
        let sg = scope_glob(scope);
        let limit = limit.max(1);
        self.limited(
            &format!(
                "SELECT s.*, count(*) OVER () AS total FROM symbols s
           LEFT JOIN symbol_rank r ON r.id = s.id
           WHERE s.rowid IN (SELECT rowid FROM symbols WHERE name = :name UNION SELECT rowid FROM symbol_search WHERE id GLOB :qualified)
             AND (s.name = :name OR substr(s.id, instr(s.id, '#') + 1) = :name) AND s.kind <> 'module' AND {SCOPE_FILTER}
           ORDER BY coalesce(r.prior, 0) DESC, s.id LIMIT :limit"
            ),
            &[(":name", &name), (":qualified", &qualified), (":scope", &scope), (":scopeGlob", &sg), (":limit", &limit)],
        )
    }

    /// Symbols other than modules under scope whose name or qualified name equals name once both drop their diacritics
    /// (search::fold, case kept), by prior (highest first) then id: the symbols with a non-ASCII id and those named the
    /// folded name exactly. Every match, for the caller to take only when there is one.
    pub fn symbols_folded(&self, name: &str, scope: &str) -> Result<Vec<SymbolFact>> {
        // no name holds whitespace: a description is never read against every symbol
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Ok(Vec::new());
        }
        let want = search::fold(name);
        let sg = scope_glob(scope);
        let mut st = self.db.prepare_cached(&format!(
            "SELECT s.* FROM symbols s LEFT JOIN symbol_rank r ON r.id = s.id
           WHERE (s.id GLOB '*[^ -~]*' OR s.name = :folded OR substr(s.id, instr(s.id, '#') + 1) = :folded)
             AND s.kind <> 'module' AND {SCOPE_FILTER}
           ORDER BY coalesce(r.prior, 0) DESC, s.id"
        ))?;
        let rows = st.query_map(
            &[
                (":folded", &want.as_ref() as &dyn rusqlite::ToSql),
                (":scope", &scope),
                (":scopeGlob", &sg),
            ],
            to_symbol,
        )?;
        let mut out = Vec::new();
        for s in rows {
            let s = s?;
            let qualified = s.id.split_once('#').map_or("", |(_, q)| q);
            if search::fold(&s.name) == want || search::fold(qualified) == want {
                out.push(s);
            }
        }
        Ok(out)
    }

    /// The innermost symbol of file containing lines start..end.
    pub fn symbol_at(&self, file: &str, start: i64, end: i64) -> Result<Option<SymbolFact>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT * FROM symbols WHERE file = ?1 AND start_line <= ?2 AND end_line >= ?3
         ORDER BY end_line - start_line, start_line DESC, start_col DESC, id DESC LIMIT 1",
            )?
            .query_row(params![file, start, end], to_symbol)
            .optional()?)
    }

    /// Names and ids of the symbols other than modules under scope, in source order.
    pub fn symbol_names(&self, scope: &str) -> Result<Vec<(String, String)>> {
        let sg = scope_glob(scope);
        let mut st = self.db.prepare_cached(&format!("SELECT s.id, s.name FROM symbols s WHERE s.kind <> 'module' AND {SCOPE_FILTER} {SYMBOL_ORDER}"))?;
        let rows = st.query_map(
            &[
                (":scope", &scope as &dyn rusqlite::ToSql),
                (":scopeGlob", &sg),
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn distinct_symbol_names(&self) -> Result<Vec<String>> {
        let mut st = self.db.prepare_cached(
            "SELECT DISTINCT name FROM symbols WHERE kind <> 'module' ORDER BY name",
        )?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn files_with_symbols(&self, scope: &str) -> Result<Vec<String>> {
        let sg = scope_glob(scope);
        let mut st = self.db.prepare_cached(&format!(
            "SELECT DISTINCT s.file FROM symbols s WHERE {SCOPE_FILTER} ORDER BY s.file"
        ))?;
        let rows = st.query_map(
            &[
                (":scope", &scope as &dyn rusqlite::ToSql),
                (":scopeGlob", &sg),
            ],
            |r| r.get(0),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn upsert_edge(&self, e: &EdgeFact) -> Result<()> {
        let p = &e.provenance;
        self.db
            .prepare_cached(&format!(
                "INSERT INTO edges (from_id, to_id, kind, dependency_types, {PROV_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (from_id, to_id, kind, prov_start_line) DO UPDATE SET dependency_types = excluded.dependency_types, {PROV_SET}"
            ))?
            .execute(params![
                e.from_id,
                e.to_id,
                e.kind,
                e.dependency_types.as_deref().unwrap_or_default().join(","),
                p.source,
                p.file,
                p.start_line,
                p.end_line,
                p.confidence,
                p.detail
            ])?;
        Ok(())
    }

    pub fn upsert_ref(&self, r: &RefFact) -> Result<()> {
        let p = &r.provenance;
        self.db
            .prepare_cached(&format!(
                "INSERT INTO refs (from_id, to_id, kind, start_line, start_col, end_line, end_col, {PROV_COLS})
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT (prov_file, start_line, start_col, to_id) DO UPDATE SET from_id = excluded.from_id, kind = excluded.kind,
           end_line = excluded.end_line, end_col = excluded.end_col, {PROV_SET}"
            ))?
            .execute(params![
                r.from_id,
                r.to_id,
                r.kind,
                r.range.start_line,
                r.range.start_col,
                r.range.end_line,
                r.range.end_col,
                p.source,
                p.file,
                p.start_line,
                p.end_line,
                p.confidence,
                p.detail
            ])?;
        Ok(())
    }

    pub fn refs_to(&self, to_id: &str) -> Result<Vec<RefFact>> {
        let mut st = self
            .db
            .prepare_cached(&format!("SELECT * FROM refs WHERE to_id = ?1 {REF_ORDER}"))?;
        let rows = st.query_map([to_id], to_ref)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn refs_from(&self, from_id: &str) -> Result<Vec<RefFact>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT * FROM refs WHERE from_id = ?1 {REF_ORDER}"
        ))?;
        let rows = st.query_map([from_id], to_ref)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_refs(&self) -> Result<Vec<RefFact>> {
        let mut st = self
            .db
            .prepare_cached(&format!("SELECT * FROM refs {REF_ORDER}"))?;
        let rows = st.query_map([], to_ref)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Distinct targets of the references whose provenance detail is detail, unordered.
    pub fn dynamic_member_targets(&self) -> Result<Vec<String>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT DISTINCT to_id FROM refs WHERE prov_detail = '{DYNAMIC_MEMBER_ACCESS}'"
        ))?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_uses(&self) -> Result<Vec<Use>> {
        let mut st = self.db.prepare_cached(
            "SELECT 'ref' AS source, from_id AS fromId, to_id AS toId, kind, prov_file AS file FROM refs
         UNION ALL SELECT 'edge', from_id, to_id, kind, prov_file FROM edges WHERE kind <> 'imports'",
        )?;
        let rows = st.query_map([], |r| {
            Ok(Use {
                source: r.get(0)?,
                from_id: r.get(1)?,
                to_id: r.get(2)?,
                kind: r.get(3)?,
                file: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn upsert_effect(&self, e: &EffectFact) -> Result<()> {
        let p = &e.provenance;
        self.db
            .prepare_cached(&format!(
                "INSERT INTO effects (symbol_id, kind, target, operation, idempotent, columns, start_line, start_col, end_line, end_col, {PROV_COLS})
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT (symbol_id, start_line, start_col, kind, target, operation) DO UPDATE SET
           idempotent = excluded.idempotent, columns = excluded.columns, end_line = excluded.end_line, end_col = excluded.end_col, {PROV_SET}"
            ))?
            .execute(params![
                e.symbol_id,
                e.kind,
                e.target,
                e.operation,
                i64::from(e.idempotent),
                e.columns.join(","),
                e.call_site.start_line,
                e.call_site.start_col,
                e.call_site.end_line,
                e.call_site.end_col,
                p.source,
                p.file,
                p.start_line,
                p.end_line,
                p.confidence,
                p.detail
            ])?;
        Ok(())
    }

    pub fn upsert_entry_point(&self, e: &EntryPointFact) -> Result<()> {
        let p = &e.provenance;
        self.db
            .prepare_cached(&format!(
                "INSERT INTO entry_points (symbol_id, kind, retryable, detail, {PROV_COLS})
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (symbol_id, kind, detail, prov_file) DO UPDATE SET retryable = excluded.retryable, {PROV_SET}"
            ))?
            .execute(params![e.symbol_id, e.kind, i64::from(e.retryable), e.detail, p.source, p.file, p.start_line, p.end_line, p.confidence, p.detail])?;
        Ok(())
    }

    pub fn upsert_finding(&self, f: &FindingFact) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO findings (id, rule_id, severity, message, file, start_line, end_line, evidence)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (id) DO UPDATE SET rule_id = excluded.rule_id, severity = excluded.severity,
           message = excluded.message, file = excluded.file, start_line = excluded.start_line,
           end_line = excluded.end_line, evidence = excluded.evidence",
            )?
            .execute(params![f.id, f.rule_id, f.severity, f.message, f.location.file, f.location.start_line, f.location.end_line, f.evidence.to_json()])?;
        Ok(())
    }

    pub fn upsert_verdict(&self, v: &VerdictFact) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO verdicts (finding_id, input_hash, model, verdict, probability)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (finding_id) DO UPDATE SET input_hash = excluded.input_hash, model = excluded.model,
           verdict = excluded.verdict, probability = excluded.probability",
            )?
            .execute(params![v.finding_id, v.input_hash, v.model, v.verdict, v.probability])?;
        Ok(())
    }

    /// The entry points and edges that files outside the list recorded on symbols of the listed files, which go when
    /// those symbols are deleted. Refs and effects are only recorded on symbols of their own file.
    pub fn facts_of_others_on(
        &self,
        files: &[String],
    ) -> Result<(Vec<EntryPointFact>, Vec<EdgeFact>)> {
        let files = json_array(files);
        let sql = |table: &str, symbol: &str| {
            format!(
                "SELECT t.* FROM symbols s JOIN {table} t ON t.{symbol} = s.id
         WHERE s.file IN (SELECT value FROM json_each(?1)) AND t.prov_file NOT IN (SELECT value FROM json_each(?1))"
            )
        };
        let mut st = self.db.prepare(&sql("entry_points", "symbol_id"))?;
        let entry_points = st
            .query_map([&files], to_entry)?
            .collect::<rusqlite::Result<_>>()?;
        let mut st = self.db.prepare(&sql("edges", "from_id"))?;
        let edges = st
            .query_map([&files], to_edge)?
            .collect::<rusqlite::Result<_>>()?;
        Ok((entry_points, edges))
    }

    /// Removes the file row and the facts the file owns through provenance.
    pub fn delete_facts_for_file(&self, path: &str) -> Result<()> {
        for sql in [
            "DELETE FROM entry_points WHERE prov_file = ?1",
            "DELETE FROM edges WHERE prov_file = ?1",
            "DELETE FROM refs WHERE prov_file = ?1",
            "DELETE FROM files WHERE path = ?1",
        ] {
            self.db.prepare_cached(sql)?.execute([path])?;
        }
        Ok(())
    }

    /// Replaces the services, routes and link edges of the workspace (inside the caller's transaction).
    pub fn replace_links(
        &self,
        services: &[ServiceFact],
        routes: &[RouteFact],
        links: &[EdgeFact],
    ) -> Result<()> {
        self.db.execute_batch(
            "DELETE FROM edges WHERE kind IN ('calls-route', 'publishes-to', 'uses-table'); DELETE FROM routes; DELETE FROM components; DELETE FROM services;",
        )?;
        for s in services {
            self.db
                .prepare_cached("INSERT INTO services (name, dir, manifest) VALUES (?1, ?2, ?3)")?
                .execute(params![s.name, s.dir, s.manifest])?;
            let Some(c) = &s.component else { continue };
            let p = &c.provenance;
            self.db
                .prepare_cached(&format!(
                    "INSERT INTO components (service, owner, system, lifecycle, provides_apis, consumes_apis, {PROV_COLS})
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
                ))?
                .execute(params![s.name, c.owner, c.system, c.lifecycle, json_array(&c.provides_apis), json_array(&c.consumes_apis), p.source, p.file, p.start_line, p.end_line, p.confidence, p.detail])?;
        }
        for r in routes {
            let p = &r.provenance;
            self.db
                .prepare_cached(&format!(
                    "INSERT INTO routes (service, method, path, handler_id, api, deprecated, schema_hash, {PROV_COLS})
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
           ON CONFLICT (service, method, path, prov_file, prov_start_line) DO NOTHING"
                ))?
                .execute(params![r.service, r.method, r.path, r.handler_id, r.api, i64::from(r.deprecated), r.schema_hash, p.source, p.file, p.start_line, p.end_line, p.confidence, p.detail])?;
        }
        for e in links {
            self.upsert_edge(e)?;
        }
        Ok(())
    }

    /// A fact about the index as a whole (see the meta table).
    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .prepare_cached("SELECT value FROM meta WHERE key = ?1")?
            .query_row([key], |r| r.get(0))
            .optional()?)
    }

    /// Records a fact about the index as a whole (inside the caller's transaction when it writes others).
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db
            .prepare_cached("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value")?
            .execute([key, value])?;
        Ok(())
    }

    pub fn list_services(&self) -> Result<Vec<ServiceFact>> {
        let mut comps = std::collections::HashMap::new();
        {
            let mut st = self.db.prepare_cached("SELECT * FROM components")?;
            let rows = st.query_map([], |r| {
                let service: String = r.get("service")?;
                let provides: String = r.get("provides_apis")?;
                let consumes: String = r.get("consumes_apis")?;
                Ok((
                    service,
                    ComponentFact {
                        owner: r.get("owner")?,
                        system: r.get("system")?,
                        lifecycle: r.get("lifecycle")?,
                        provides_apis: json_strings(&provides),
                        consumes_apis: json_strings(&consumes),
                        provenance: prov(r, 6)?,
                    },
                ))
            })?;
            for row in rows {
                let (k, v) = row?;
                comps.insert(k, v);
            }
        }
        let mut st = self
            .db
            .prepare_cached("SELECT name, dir, manifest FROM services ORDER BY name")?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (name, dir, manifest) = row?;
            let component = comps.remove(&name);
            out.push(ServiceFact {
                name,
                dir,
                manifest,
                component,
            });
        }
        Ok(out)
    }

    pub fn list_routes(&self) -> Result<Vec<RouteFact>> {
        let mut st = self
            .db
            .prepare_cached(&format!("SELECT * FROM routes {ROUTE_ORDER}"))?;
        let rows = st.query_map([], to_route)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_all_findings(&self) -> Result<()> {
        self.db.execute_batch("DELETE FROM findings")?;
        Ok(())
    }

    pub fn get_file(&self, path: &str) -> Result<Option<FileFact>> {
        Ok(self
            .db
            .prepare_cached("SELECT * FROM files WHERE path = ?1")?
            .query_row([path], to_file)
            .optional()?)
    }

    /// The files whose stored facts hold one of these values, with those where one was concealed when concealed is set.
    pub fn files_holding(&self, values: &[String], concealed: bool) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        let mut take = |sql: &str, p: &[&str]| -> Result<()> {
            let mut st = self.db.prepare_cached(sql)?;
            let rows = st.query_map(rusqlite::params_from_iter(p), |r| r.get(0))?;
            for r in rows {
                out.insert(r?);
            }
            Ok(())
        };
        if concealed {
            take("SELECT path FROM files WHERE concealed = 1", &[])?;
        }
        for v in values {
            for (table, file, columns) in [
                ("symbols", "file", "signature || ' ' || decorators"),
                ("edges", "prov_file", "to_id || ' ' || prov_detail"),
                ("refs", "prov_file", "prov_detail"),
                (
                    "effects",
                    "prov_file",
                    "target || ' ' || operation || ' ' || columns || ' ' || prov_detail",
                ),
                ("entry_points", "prov_file", "detail || ' ' || prov_detail"),
            ] {
                take(
                    &format!("SELECT DISTINCT {file} FROM {table} WHERE instr({columns}, ?1) > 0"),
                    &[v],
                )?;
            }
            take(
                "SELECT DISTINCT s.file FROM symbol_text t JOIN symbols s ON s.rowid = t.rowid
                 WHERE instr(t.signature || ' ' || t.doc, ?1) > 0",
                &[&search::words(v).join(" ")],
            )?;
        }
        Ok(out)
    }

    /// Removes the findings and cached check results that hold one of these values: they are computed again.
    pub fn forget_results(&self, values: &[String]) -> Result<()> {
        for v in values {
            let quoted = js::quote(v);
            let v = &quoted[1..quoted.len() - 1];
            self.db
                .execute("DELETE FROM check_cache WHERE instr(results, ?1) > 0", [v])?;
            self.db.execute(
                "DELETE FROM findings WHERE instr(message || ' ' || evidence, ?1) > 0",
                [v],
            )?;
        }
        Ok(())
    }

    /// Removes those in which a value was concealed: it may be none by now.
    pub fn forget_redacted_results(&self) -> Result<()> {
        self.db.execute_batch(
            "DELETE FROM check_cache WHERE instr(results, ' chars]') > 0;
             DELETE FROM findings WHERE instr(message || evidence, ' chars]') > 0;",
        )?;
        Ok(())
    }

    /// Notes that what a meta key stands for is done. It waits for no writer and does not fail: the note then lacks,
    /// and the next run does the same again.
    pub fn note_done(&self, key: &str, value: &str) {
        let sql = "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)";
        let _ = match unwaiting(&self.db) {
            Some(own) => own.and_then(|own| own.execute(sql, [key, value])),
            None => self.db.execute(sql, [key, value]),
        };
    }

    pub fn list_other_files(&self) -> Result<Vec<OtherFile>> {
        let mut st = self.db.prepare_cached(
            "SELECT path, size, mtime_ms, ctime_ms, ino, checked_ms, secrets, unread FROM other_files ORDER BY path",
        )?;
        let rows = st.query_map([], |r| {
            Ok(OtherFile {
                path: r.get(0)?,
                size: r.get(1)?,
                mtime_ms: r.get(2)?,
                ctime_ms: r.get(3)?,
                ino: r.get(4)?,
                checked_ms: r.get(5)?,
                secrets: r.get::<_, i64>(6)? == 1,
                unread: r.get::<_, i64>(7)? == 1,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn upsert_other_file(&self, f: &OtherFile) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT OR REPLACE INTO other_files VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?
            .execute(params![
                f.path,
                f.size as i64,
                f.mtime_ms,
                f.ctime_ms,
                f.ino,
                f.checked_ms,
                i64::from(f.secrets),
                i64::from(f.unread)
            ])?;
        Ok(())
    }

    pub fn delete_other_file(&self, path: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM other_files WHERE path = ?1", [path])?;
        Ok(())
    }

    /// See note_old_pages.
    pub fn note_old_pages(&self) -> Result<()> {
        note_old_pages(&self.db)
    }

    /// See remove_old_pages.
    pub fn remove_old_pages(&self) {
        remove_old_pages(&self.db);
    }

    /// Merges the search index, which keeps the words of deleted rows until then.
    pub fn merge_search(&self) -> Result<()> {
        self.db.execute(
            "INSERT INTO symbol_text(symbol_text) VALUES ('optimize')",
            [],
        )?;
        Ok(())
    }

    pub fn list_files(&self) -> Result<Vec<FileFact>> {
        let mut st = self
            .db
            .prepare_cached("SELECT * FROM files ORDER BY path")?;
        let rows = st.query_map([], to_file)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The facts key of every indexed file: what its facts and everything an analysis of it can see were made from.
    pub fn facts_keys(&self) -> Result<std::collections::HashMap<String, String>> {
        let mut st = self
            .db
            .prepare_cached("SELECT path, facts_key FROM file_stats")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_file_stats(&self) -> Result<Vec<FileStat>> {
        let mut st = self
            .db
            .prepare_cached("SELECT * FROM file_stats ORDER BY path")?;
        let rows = st.query_map([], |r| {
            let deps: String = r.get("deps")?;
            Ok(FileStat {
                path: r.get("path")?,
                size: r.get::<_, f64>("size")?,
                mtime_ms: r.get("mtime_ms")?,
                ctime_ms: r.get("ctime_ms")?,
                ino: r.get("ino")?,
                checked_ms: r.get("checked_ms")?,
                deps_key: r.get("deps_key")?,
                deps: json_strings(&deps),
                interface_hash: r.get("interface_hash")?,
                facts_key: r.get("facts_key")?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn upsert_file_stat(&self, s: &FileStat) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO file_stats (path, size, mtime_ms, ctime_ms, ino, checked_ms, deps_key, deps, interface_hash, facts_key) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (path) DO UPDATE SET size = excluded.size, mtime_ms = excluded.mtime_ms, ctime_ms = excluded.ctime_ms, ino = excluded.ino, checked_ms = excluded.checked_ms,
           deps_key = excluded.deps_key, deps = excluded.deps, interface_hash = excluded.interface_hash, facts_key = excluded.facts_key",
            )?
            .execute(params![s.path, s.size as i64, s.mtime_ms, s.ctime_ms, s.ino, s.checked_ms, s.deps_key, json_array(&s.deps), s.interface_hash, s.facts_key])?;
        Ok(())
    }

    /// Sets the Merkle hash of a file whose facts stay as they are.
    pub fn update_merkle_hash(&self, path: &str, merkle_hash: &str) -> Result<()> {
        self.db
            .prepare_cached("UPDATE files SET merkle_hash = ?2 WHERE path = ?1")?
            .execute(params![path, merkle_hash])?;
        Ok(())
    }

    pub fn list_check_cache(&self, phase: &str) -> Result<Vec<CheckCacheRow>> {
        let mut st = self.db.prepare_cached("SELECT file, input_hash AS inputHash, results FROM check_cache WHERE phase = ?1 ORDER BY file")?;
        let rows = st.query_map([phase], |r| {
            Ok(CheckCacheRow {
                file: r.get(0)?,
                input_hash: r.get(1)?,
                results: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn upsert_check_cache(&self, phase: &str, r: &CheckCacheRow) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO check_cache (phase, file, input_hash, results) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (phase, file) DO UPDATE SET input_hash = excluded.input_hash, results = excluded.results",
            )?
            .execute(params![phase, r.file, r.input_hash, r.results])?;
        Ok(())
    }

    pub fn delete_check_cache(&self, phase: &str, file: &str) -> Result<()> {
        self.db
            .prepare_cached("DELETE FROM check_cache WHERE phase = ?1 AND file = ?2")?
            .execute(params![phase, file])?;
        Ok(())
    }

    pub fn get_symbol(&self, id: &str) -> Result<Option<SymbolFact>> {
        Ok(self
            .db
            .prepare_cached("SELECT * FROM symbols WHERE id = ?1")?
            .query_row([id], to_symbol)
            .optional()?)
    }

    /// The search words of a symbol (store::search::text_row: name, scope, signature, doc) and its prior.
    pub fn symbol_words(&self, id: &str) -> Result<Option<([String; 4], f64)>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT t.name, t.scope, t.signature, t.doc, coalesce(r.prior, 0) FROM symbols s
                 JOIN symbol_text t ON t.rowid = s.rowid LEFT JOIN symbol_rank r ON r.id = s.id WHERE s.id = ?1",
            )?
            .query_row([id], |r| {
                Ok(([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?], r.get(4)?))
            })
            .optional()?)
    }

    /// The call-graph prior of each of ids that has one (symbol_rank).
    pub fn symbol_priors(&self, ids: &[String]) -> Result<std::collections::HashMap<String, f64>> {
        let mut st = self.db.prepare_cached(
            "SELECT id, prior FROM symbol_rank WHERE id IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = st.query_map([json_array(ids)], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The symbols among ids that exist, unordered.
    pub fn symbols_with_ids(&self, ids: &[String]) -> Result<Vec<SymbolFact>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut st = self.db.prepare_cached(
            "SELECT * FROM symbols WHERE id IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = st.query_map([json_array(ids)], to_symbol)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_tables(&self) -> Result<Vec<SymbolFact>> {
        let mut st = self
            .db
            .prepare_cached("SELECT * FROM symbols WHERE kind IN ('table', 'view') ORDER BY id")?;
        let rows = st.query_map([], to_symbol)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_symbols(&self, file: Option<&str>) -> Result<Vec<SymbolFact>> {
        let rows: Vec<SymbolFact> = match file {
            None => {
                let mut st = self
                    .db
                    .prepare_cached(&format!("SELECT * FROM symbols {SYMBOL_ORDER}"))?;
                st.query_map([], to_symbol)?
                    .collect::<rusqlite::Result<_>>()?
            }
            Some(f) => {
                let mut st = self.db.prepare_cached(&format!(
                    "SELECT * FROM symbols WHERE file = ?1 {SYMBOL_ORDER}"
                ))?;
                st.query_map([f], to_symbol)?
                    .collect::<rusqlite::Result<_>>()?
            }
        };
        Ok(rows)
    }

    fn kind_slots(kinds: &[&str]) -> Vec<String> {
        assert!(
            !kinds.is_empty() && kinds.len() <= EDGE_KIND_SLOTS,
            "an edge query takes 1 to {EDGE_KIND_SLOTS} kinds, got {}",
            kinds.len()
        );
        (0..EDGE_KIND_SLOTS)
            .map(|i| kinds.get(i).unwrap_or(&kinds[0]).to_string())
            .collect()
    }

    /// Unresolved calls whose name is one of symbol's, so that they may reach it: not those through a function value,
    /// whose name is a variable's.
    pub fn calls_maybe_to(&self, symbol: &SymbolFact) -> Result<Vec<EdgeFact>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT edges.* FROM edges JOIN files ON files.path = edges.prov_file
             WHERE to_id = 'unresolved:' || ?1 AND kind = 'calls' AND prov_detail <> ?2
             AND files.language = (SELECT language FROM files WHERE path = ?3)
             AND (?4 OR prov_detail <> ?5) {EDGE_ORDER}"
        ))?;
        // a member of a value is never a Go function
        let member = symbol.kind != "function" || !symbol.file.ends_with(".go");
        let rows = st.query_map(
            params![
                symbol.name,
                FUNCTION_VALUE,
                symbol.file,
                member,
                UNKNOWN_MEMBER
            ],
            to_edge,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn edges_at(&self, column: &str, id: &str, kinds: Option<&[&str]>) -> Result<Vec<EdgeFact>> {
        let rows = match kinds {
            None => {
                let mut st = self.db.prepare_cached(&format!(
                    "SELECT * FROM edges WHERE {column} = ? AND {MAY_BE_OURS} {EDGE_ORDER}"
                ))?;
                st.query_map([id], to_edge)?
                    .collect::<rusqlite::Result<_>>()?
            }
            Some(k) => {
                let slots = Self::kind_slots(k);
                let mut st = self.db.prepare_cached(&format!("SELECT * FROM edges WHERE {column} = ? AND kind IN (?, ?, ?, ?, ?) AND {MAY_BE_OURS} {EDGE_ORDER}"))?;
                st.query_map(
                    params![id, slots[0], slots[1], slots[2], slots[3], slots[4]],
                    to_edge,
                )?
                .collect::<rusqlite::Result<_>>()?
            }
        };
        Ok(rows)
    }

    /// Edges from a symbol, of the given kinds (every kind when None), without the calls MAY_BE_OURS leaves out.
    pub fn edges_from(&self, from_id: &str, kinds: Option<&[&str]>) -> Result<Vec<EdgeFact>> {
        self.edges_at("from_id", from_id, kinds)
    }

    /// Edges to a target, of the given kinds (every kind when None).
    pub fn edges_to(&self, to_id: &str, kinds: Option<&[&str]>) -> Result<Vec<EdgeFact>> {
        self.edges_at("to_id", to_id, kinds)
    }

    /// Calls f with every edge of a kind, in the order of list_edges, one held at a time.
    pub fn each_edge(&self, kind: &str, mut f: impl FnMut(EdgeFact)) -> Result<()> {
        let mut st = self
            .db
            .prepare_cached(&format!("SELECT * FROM edges WHERE kind = ?1 {EDGE_ORDER}"))?;
        for e in st.query_map([kind], to_edge)? {
            f(e?);
        }
        Ok(())
    }

    pub fn list_edges(&self, kind: Option<&str>) -> Result<Vec<EdgeFact>> {
        let rows = match kind {
            None => {
                let mut st = self
                    .db
                    .prepare_cached(&format!("SELECT * FROM edges {EDGE_ORDER}"))?;
                st.query_map([], to_edge)?
                    .collect::<rusqlite::Result<_>>()?
            }
            Some(k) => {
                let mut st = self
                    .db
                    .prepare_cached(&format!("SELECT * FROM edges WHERE kind = ?1 {EDGE_ORDER}"))?;
                st.query_map([k], to_edge)?
                    .collect::<rusqlite::Result<_>>()?
            }
        };
        Ok(rows)
    }

    /// The distinct (from, to, kind) triples of the edges of the given kinds, without provenance: the links a call-graph
    /// count needs, read without loading each edge.
    pub fn call_links(&self, kinds: &[&str]) -> Result<Vec<(String, String, String)>> {
        let slots = Self::kind_slots(kinds);
        let mut st = self.db.prepare_cached(&format!(
            "SELECT DISTINCT from_id, to_id, kind FROM edges WHERE kind IN (?, ?, ?, ?, ?) AND {MAY_BE_OURS}"
        ))?;
        let rows = st.query_map(
            params![slots[0], slots[1], slots[2], slots[3], slots[4]],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The distinct (file of the call, file of the callee) pairs of the calls and instantiates edges made in TS/JS
    /// files: all the file-level call graph of those files needs, reading only their edges through the provenance
    /// index and not each edge's provenance. The callee's file is its symbol's; a callee the index
    /// has no symbol for (an unresolved declaration) is in the file before its id's "#", and an id without one names
    /// no file, so it links nothing.
    pub fn call_file_links(&self) -> Result<Vec<(String, String)>> {
        let mut st = self.db.prepare_cached(
            "SELECT DISTINCT e.prov_file, COALESCE(s.file, CASE WHEN instr(e.to_id, '#') > 0 THEN substr(e.to_id, 1, instr(e.to_id, '#') - 1) END) AS callee
             FROM files f CROSS JOIN edges e ON e.prov_file = f.path LEFT JOIN symbols s ON s.id = e.to_id
             WHERE f.language IN ('typescript', 'javascript') AND e.kind IN ('calls', 'instantiates') AND callee IS NOT NULL",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn effects_of(&self, symbol_id: &str) -> Result<Vec<EffectFact>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT * FROM effects WHERE symbol_id = ?1 {EFFECT_ORDER}"
        ))?;
        let rows = st.query_map([symbol_id], to_effect)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_effects(&self) -> Result<Vec<EffectFact>> {
        let mut st = self
            .db
            .prepare_cached(&format!("SELECT * FROM effects {EFFECT_ORDER}"))?;
        let rows = st.query_map([], to_effect)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn entry_points_of(&self, symbol_id: &str) -> Result<Vec<EntryPointFact>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT * FROM entry_points WHERE symbol_id = ?1 AND {ENTRY_ONCE} {ENTRY_ORDER}"
        ))?;
        let rows = st.query_map([symbol_id], to_entry)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_entry_points(&self) -> Result<Vec<EntryPointFact>> {
        let mut st = self.db.prepare_cached(&format!(
            "SELECT * FROM entry_points WHERE {ENTRY_ONCE} {ENTRY_ORDER}"
        ))?;
        let rows = st.query_map([], to_entry)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_findings(&self) -> Result<Vec<FindingFact>> {
        let mut st = self
            .db
            .prepare_cached("SELECT * FROM findings ORDER BY file, start_line, rule_id, id")?;
        let rows = st.query_map([], |r| {
            let ev: String = r.get("evidence")?;
            Ok(FindingFact {
                id: r.get("id")?,
                rule_id: r.get("rule_id")?,
                severity: r.get("severity")?,
                message: r.get("message")?,
                location: Location {
                    file: r.get("file")?,
                    start_line: r.get("start_line")?,
                    end_line: r.get("end_line")?,
                },
                evidence: js::parse_json(&ev).unwrap_or(Value::Null),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_verdict(&self, finding_id: &str) -> Result<Option<VerdictFact>> {
        Ok(self
            .db
            .prepare_cached("SELECT * FROM verdicts WHERE finding_id = ?1")?
            .query_row([finding_id], |r| {
                Ok(VerdictFact {
                    finding_id: r.get("finding_id")?,
                    input_hash: r.get("input_hash")?,
                    model: r.get("model")?,
                    verdict: r.get("verdict")?,
                    probability: r.get("probability")?,
                })
            })
            .optional()?)
    }

    /// Every row of every fact table in primary-key order, as the JS values bun:sqlite returned.
    pub fn dump(&self) -> Result<Value> {
        let mut out = js::Object::new();
        for t in TABLES {
            let mut st = self
                .db
                .prepare(&format!("SELECT * FROM {t} {}", dump_order(t)))?;
            let names: Vec<String> = st.column_names().map(str::to_string).collect();
            let rows = st.query_map([], |r| {
                let mut o = js::Object::new();
                for (i, n) in names.iter().enumerate() {
                    let v = cell(r.get_ref(i)?);
                    // what only tells of a secret is left out where there is none
                    let none = match n.as_str() {
                        "secrets" => v == Value::Number(0.0),
                        "concealed" => v == Value::Number(0.0) || v == Value::str(""),
                        _ => false,
                    };
                    if !none {
                        o.insert(n.clone(), v);
                    }
                }
                Ok(Value::Object(o))
            })?;
            out.insert(
                t.to_string(),
                Value::Array(rows.collect::<rusqlite::Result<_>>()?),
            );
        }
        Ok(Value::Object(out))
    }

    /// Runs one statement with no result rows (PRAGMAs of the blast worktree copy).
    pub fn run(&self, sql: &str) -> Result<()> {
        let mut st = self.db.prepare(sql)?;
        let mut rows = st.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }
}

fn master_of(db: &Connection) -> Result<Vec<(String, String, String)>> {
    let mut st = db.prepare(
        "SELECT type, name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY type, name",
    )?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn expected_master() -> &'static [(String, String, String)] {
    static EXPECTED: OnceLock<Vec<(String, String, String)>> = OnceLock::new();
    EXPECTED
        .get_or_init(|| {
            let scratch = Connection::open_in_memory().expect("open in-memory scratch DB");
            scratch.execute_batch(DDL).expect("apply schema DDL");
            master_of(&scratch).expect("read scratch sqlite_master")
        })
        .as_slice()
}

/// What a database file is to this build.
#[derive(PartialEq)]
enum Schema {
    Current,
    Empty,
    /// A skim index with the tables of another build.
    OtherBuild,
    /// Not a skim index, or one with tables or views that are not skim's.
    Foreign,
}

fn schema_of(db: &Connection) -> Result<Schema> {
    // all from one state of the file: with a commit in between, a new index would have tables but no version
    let _state = db
        .is_autocommit()
        .then(|| db.unchecked_transaction())
        .transpose()?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == SCHEMA_VERSION && master_of(db)? == expected_master() {
        return Ok(Schema::Current);
    }
    let tables: Vec<String> = db
        .prepare("SELECT DISTINCT tbl_name FROM sqlite_master")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if version == 0 {
        return Ok(if tables.is_empty() {
            Schema::Empty
        } else {
            Schema::Foreign
        });
    }
    // SQLite keeps each search index in tables of its own
    let ours = |t: &String| {
        let table = ["_data", "_idx", "_content", "_docsize", "_config"]
            .iter()
            .find_map(|end| t.strip_suffix(end))
            .filter(|t| matches!(*t, "symbol_search" | "symbol_text"))
            .unwrap_or(t);
        SCHEMA_TABLES.contains(&table)
    };
    // columns every build has had, and hardly anyone else's tables of these names
    let marks: i64 = db.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('files') WHERE name IN ('content_hash', 'merkle_hash'))
         + (SELECT count(*) FROM pragma_table_info('symbols') WHERE name IN ('signature', 'body_hash'))
         + (SELECT count(*) FROM pragma_table_info('edges') WHERE name IN ('from_id', 'prov_file'))",
        [],
        |r| r.get(0),
    )?;
    Ok(if marks == 6 && tables.iter().all(ours) {
        Schema::OtherBuild
    } else {
        Schema::Foreign
    })
}

fn not_ours(path: &str, schema: &Schema) -> StoreError {
    StoreError::NotOurs(if *schema == Schema::OtherBuild {
        format!("{path} was made by another skim build")
    } else {
        format!(
            "{path} is not a skim index or holds tables that are not skim's, so it is left as it is: move it away \
             and run skim index"
        )
    })
}

/// Notes, in the transaction that replaces what may hold a secret, that its old pages are still to be removed.
fn note_old_pages(db: &Connection) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('old_pages', '1')",
        [],
    )?;
    Ok(())
}

/// Another connection to the same file that waits for no lock; None for an index in memory.
fn unwaiting(db: &Connection) -> Option<rusqlite::Result<Connection>> {
    let path = db.path().filter(|p| !p.is_empty())?;
    let own = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    );
    Some(own.and_then(|own| {
        own.busy_timeout(Duration::ZERO)?;
        Ok(own)
    }))
}

/// Removes the old pages noted: copies the log into the file, over them, and empties it. While another process reads
/// an older state or writes, or when no more files can be opened, they and the note stay and the next index run tries
/// again. No error and no wait, as what was committed is sound.
fn remove_old_pages(db: &Connection) {
    let noted = db.query_row("SELECT 1 FROM meta WHERE key = 'old_pages'", [], |_| Ok(()));
    if noted.is_err() {
        return;
    }
    let clear = "DELETE FROM meta WHERE key = 'old_pages'";
    let _ = match unwaiting(db) {
        Some(own) => own.and_then(|own| {
            let busy: i64 = own.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            if busy == 0 {
                own.execute(clear, [])
            } else {
                Ok(0)
            }
        }),
        None => db.execute(clear, []),
    };
}

/// Gives an empty database the schema, and empties the index of another build for it: its facts are read from the
/// sources again. In one transaction, so that another process sees the old index or the new one, and one that waited
/// for the lock finds the work done.
fn make_schema(db: &Connection, path: &str) -> Result<()> {
    // dropping a table would delete its rows one by one, through the cascades
    db.execute_batch("PRAGMA foreign_keys = OFF; BEGIN IMMEDIATE")?;
    let made = (|| {
        let schema = schema_of(db)?;
        match schema {
            Schema::Current => return Ok(false),
            Schema::Foreign => return Err(not_ours(path, &schema)),
            Schema::Empty => db.execute_batch(DDL)?,
            Schema::OtherBuild => {
                // the counter goes on, as a running process may hold what it derived from the old facts under a number
                let generation: Option<String> = if db.table_exists(None, "meta")? {
                    db.query_row("SELECT value FROM meta WHERE key = 'generation'", [], |r| {
                        r.get(0)
                    })
                    .optional()?
                } else {
                    None
                };
                for t in SCHEMA_TABLES {
                    db.execute_batch(&format!("DROP TABLE IF EXISTS {t}"))?;
                }
                db.execute_batch(DDL)?;
                if let Some(g) = generation {
                    db.execute(
                        "INSERT INTO meta (key, value) VALUES ('generation', ?1)",
                        [g],
                    )?;
                }
                note_old_pages(db)?;
            }
        }
        Ok(schema == Schema::OtherBuild)
    })();
    match made {
        Ok(emptied) => {
            db.execute_batch("COMMIT")?;
            if emptied {
                remove_old_pages(db);
                say("the index was made by another skim build and is rebuilt from the sources");
            }
            Ok(())
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Resolves parent-directory symlinks (such as /var -> /private/var on macOS) while preserving the final path
/// component so SQLITE_OPEN_NOFOLLOW still rejects a database file that is itself a symbolic link.
fn resolve_db_parent(path: &str) -> PathBuf {
    let p = Path::new(path);
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(real_parent) = std::fs::canonicalize(parent_dir) {
            return real_parent.join(name);
        }
    }
    p.to_path_buf()
}

/// Opens a database file (or ":memory:"), giving it the schema when it is empty or the index of another build; never
/// follows a symbolic link.
pub fn open_database(path: &str) -> Result<Store> {
    let opened = if path == ":memory:" {
        Connection::open_in_memory()
    } else {
        Connection::open_with_flags(
            resolve_db_parent(path),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
                | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
    };
    opened
        .map_err(StoreError::from)
        .and_then(|db| Store::new(db, path))
        .map_err(|e| explain(path, e))
}

/// Names the file and what to do when it is not a database at all or a link.
fn explain(path: &str, e: StoreError) -> StoreError {
    match &e {
        StoreError::Sqlite(s) if s.sqlite_error_code() == Some(ErrorCode::NotADatabase) => {
            not_ours(path, &Schema::Foreign)
        }
        StoreError::Sqlite(_)
            if std::fs::symlink_metadata(resolve_db_parent(path)).is_ok_and(|m| m.is_symlink()) =>
        {
            StoreError::NotOurs(format!(
                "{path} is a symbolic link, which skim does not follow, so it is left as it is: remove the link and \
                 run skim index"
            ))
        }
        _ => e,
    }
}

/// Opens a published index file read-only, as it is: None when the file does not exist (it is never created); never
/// follows a symbolic link.
pub fn open_readonly(path: &str) -> Result<Option<Store>> {
    open_as_it_is(path).map_err(|e| explain(path, e))
}

fn open_as_it_is(path: &str) -> Result<Option<Store>> {
    let resolved = resolve_db_parent(path);
    if std::fs::symlink_metadata(&resolved).is_err() {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        &resolved,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(BUSY_TIMEOUT)?;
    db.execute_batch("PRAGMA cache_size = -131072; PRAGMA mmap_size = 536870912;")?;
    let schema = schema_of(&db)?;
    if schema != Schema::Current {
        return Err(not_ours(path, &schema));
    }
    Ok(Some(Store {
        db,
        tx_depth: Cell::new(0),
        shared: RefCell::new(Shared::default()),
    }))
}

/// Opens <root>/.skim/skim.db, the one index of the workspace at root.
pub fn open(root: &str) -> Result<Store> {
    let dir = npath::join(&[root, SKIM_DIR]);
    fsx::mkdir_all(Path::new(&dir)).map_err(StoreError::Io)?;
    open_database(&npath::join(&[&dir, "skim.db"]))
}

/// Whether a failure is SQLite's report of a damaged index (SQLITE_CORRUPT, SQLITE_NOTADB). StoreError decides that by
/// the error code and puts it into words, which are read here, as most errors reach the command as text. It only
/// starts a check of the file. Messages about the vectors name their database: skim never replaces that one.
pub fn reports_damage(message: &str) -> bool {
    (message.contains(MALFORMED) || message.contains("file is not a database"))
        && !message.contains(crate::embed::VECTORS_DB)
}

/// Whether check finds the database damaged; an error when it cannot tell.
fn damaged(db: &Connection) -> Result<bool> {
    match db.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0)) {
        Ok(found) => Ok(found != "ok"),
        Err(e) => match StoreError::from(e) {
            e if reports_damage(&e.to_string()) => Ok(true),
            e => Err(e),
        },
    }
}

impl Store {
    pub fn is_damaged(&self) -> Result<bool> {
        damaged(&self.db)
    }
}

/// Whether SQLite could read every entry of the list of tables of a damaged database, and each is one definition and
/// nothing more: it leaves out an entry it cannot read, so without this a changed list would pass for the index of
/// another build. The text of an entry is only looked at and never run, as the file may come from anyone; the DROP
/// statements are compiled, which fails for a name SQLite does not know, and never run either.
fn list_is_whole(db: &Connection) -> Result<bool> {
    let mut st = db.prepare("SELECT type, name, sql FROM sqlite_master WHERE sql IS NOT NULL")?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (Ok(kind), Ok(name), Ok(sql)) = (
            r.get::<_, String>(0),
            r.get::<_, String>(1),
            r.get::<_, String>(2),
        ) else {
            return Ok(false);
        };
        let quoted = name.replace('"', "\"\"");
        let whole = match kind.as_str() {
            "table" => !sql.contains(';') && db.table_exists(None, name.as_str())?,
            "index" => {
                !sql.contains(';') && db.prepare(&format!("DROP INDEX \"{quoted}\"")).is_ok()
            }
            "trigger" => {
                sql.ends_with("END") && db.prepare(&format!("DROP TRIGGER \"{quoted}\"")).is_ok()
            }
            _ => false,
        };
        if !whole || !sql.starts_with("CREATE ") {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The right to replace the damaged index of a workspace, held by one process at a time: a lock on the .skim directory
/// itself, so it leaves no file and ends with the process.
pub struct Repair {
    _lock: std::fs::File,
    dir: PathBuf,
    path: String,
}

impl Repair {
    /// Waits for the right to replace the index at root, then checks the file: None when it is sound (another process
    /// may have replaced it meanwhile), an error when it is damaged and may not be skim's. It is skim's when its list
    /// of tables can still be read whole and names skim's tables and nothing else.
    pub fn begin(root: &str) -> Result<Option<Repair>> {
        let path = npath::join(&[root, SKIM_DIR, "skim.db"]);
        let file = resolve_db_parent(&path);
        let dir = file.parent().unwrap_or(Path::new(".")).to_path_buf();
        let cannot_lock = |e: std::io::Error| {
            StoreError::Io(format!(
                "{path} reports damage and is left as it is, since {} cannot be locked ({e}): make sure no skim is \
                 running, remove skim.db, skim.db-wal and skim.db-shm there, then run skim index",
                dir.display()
            ))
        };
        let lock = std::fs::File::open(&dir).map_err(cannot_lock)?;
        let mut wait = patience(REPAIR_WAIT);
        let mut attempt = 0;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if wait(attempt) => attempt += 1,
                Err(std::fs::TryLockError::WouldBlock) => return Err(StoreError::Busy),
                Err(std::fs::TryLockError::Error(e)) => return Err(cannot_lock(e)),
            }
        }
        let repair = Repair {
            _lock: lock,
            dir,
            path,
        };
        Ok(repair.needed()?.then_some(repair))
    }

    /// The file for reading and writing, never created.
    fn open(&self) -> Result<Connection> {
        let mut db = Connection::open_with_flags(
            self.dir.join("skim.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
                | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|e| explain(&self.path, e.into()))?;
        db.busy_handler(Some(patience(WRITE_WAIT)))?;
        Ok(db)
    }

    fn needed(&self) -> Result<bool> {
        let db = self.open()?;
        if !damaged(&db)? {
            return Ok(false);
        }
        // lets SQLite read what is left of a file that is shorter than its header says
        db.execute_batch("PRAGMA writable_schema = ON")?;
        match schema_of(&db) {
            Ok(Schema::Current) => Ok(true),
            Ok(Schema::OtherBuild) if list_is_whole(&db)? => Ok(true),
            Err(e) if !reports_damage(&e.to_string()) => Err(e),
            _ => Err(StoreError::NotOurs(format!(
                "{} is damaged and cannot be recognised as a skim index, so it is left as it is: move it away together \
                 with skim.db-wal and skim.db-shm, if they are there, and run skim index",
                self.path
            ))),
        }
    }

    /// Replaces the damaged index by the one fill makes in the new, empty store it is given. The new index is built in
    /// a file of its own and copied over the old one in one write transaction, so other processes read the old
    /// database or the whole new one, and a process that dies leaves one of the two. The old file is neither removed
    /// nor renamed: its write-ahead log belongs to it.
    pub fn replace(
        self,
        fill: impl FnOnce(Store) -> std::result::Result<Store, String>,
    ) -> Result<()> {
        say(
            "the index is damaged and is rebuilt from the sources; cached --system1 verdicts are lost",
        );
        self.remove_partials();
        let partial = self
            .dir
            .join(format!("skim.db.{}.partial", fsx::unique_suffix()));
        let built = (|| -> Result<()> {
            let new = fill(open_database(&partial.to_string_lossy())?)?;
            let mut old = self.open()?;
            old.execute_batch("PRAGMA writable_schema = ON")?;
            // a running process may hold what it derived from the old facts under their number
            let before = old
                .query_row("SELECT value FROM meta WHERE key = 'generation'", [], |r| {
                    r.get::<_, String>(0)
                })
                .ok()
                .and_then(|g| g.parse::<u64>().ok())
                .unwrap_or_else(|| (crate::telemetry::now_ms() / 1000) as u64);
            new.set_meta("generation", &(before + 1).to_string())?;
            // its own log goes first: on disk are then the old index, the new one and the log of the copy
            new.run("PRAGMA wal_checkpoint(TRUNCATE)")?;
            if Backup::new(&new.db, &mut old)?.step(-1)? != StepResult::Done {
                return Err(StoreError::Busy);
            }
            // nothing of the old file stays behind the new index; a reader of the old snapshot leaves it to a later one
            old.busy_timeout(Duration::from_secs(1))?;
            let _ = old.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            Ok(())
        })();
        self.remove_partials();
        built.map_err(|e| {
            StoreError::Failed(format!(
                "{} is damaged and could not be replaced, so it is left as it is: {e}",
                self.path
            ))
        })
    }

    /// Removes the new indexes that this process or a dead one did not finish: under the lock nobody else makes one.
    fn remove_partials(&self) {
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if is_partial(&e.file_name().to_string_lossy())
                && std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_file())
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// skim.db.<process>-<number>.partial and the files SQLite keeps beside it.
fn is_partial(name: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix("skim.db.")
        .and_then(|n| n.split_once(".partial"))
        .is_some_and(|(id, end)| {
            matches!(end, "" | "-wal" | "-shm" | "-journal")
                && id
                    .split_once('-')
                    .is_some_and(|(pid, n)| number(pid) && number(n))
        })
}

#[allow(dead_code)]
fn _unused(_: Sql) {}

pub mod search;

#[cfg(test)]
mod tests;
