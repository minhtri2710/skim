//! The SQLite index (src/store/db.ts): schema v1, identical DDL, upserts keyed like the reference, and the reads
//! callers rely on in the reference's row order.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;

use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::js::{self, Value};
use crate::model::*;
use crate::{fsx, npath};

pub const SKIM_DIR: &str = ".skim";
pub const SCHEMA_VERSION: i64 = 1;
pub const DDL: &str = include_str!("schema.sql");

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
/// Every table of the schema: the fact tables, the stat cache, the check cache and the symbol search index.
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
    "file_stats",
    "check_cache",
    "symbol_search",
];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    SchemaMismatch(String),
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    Io(String),
    /// A failure of the work a transaction wraps (the message the caller reports).
    #[error("{0}")]
    Failed(String),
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
    pub checked_ms: f64,
    pub deps_key: String,
    pub deps: Vec<String>,
    /// What other files can see of this one; see schema.sql.
    pub interface_hash: String,
    /// Hash of what the file's facts were extracted from; see schema.sql.
    pub facts_key: String,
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
const ENTRY_ORDER: &str = "ORDER BY symbol_id, kind, detail";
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

impl Store {
    fn new(db: Connection) -> Result<Store> {
        db.execute_batch("PRAGMA foreign_keys = ON")?;
        db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        db.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA temp_store = MEMORY; PRAGMA cache_size = -131072; PRAGMA mmap_size = 536870912;")?;
        init_schema(&db)?;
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
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.execute_batch("PRAGMA cache_size = -131072; PRAGMA mmap_size = 536870912;")?;
        Ok(Some(Store {
            db,
            tx_depth: Cell::new(0),
            shared: RefCell::new(Shared::default()),
        }))
    }

    /// Runs read for the shared table of pick, or returns what it read since the last change.
    fn shared_read<T>(
        &self,
        pick: impl Fn(&mut Shared) -> &mut Option<Arc<Vec<T>>>,
        read: impl FnOnce() -> Result<Vec<T>>,
    ) -> Result<Arc<Vec<T>>> {
        let changes = (
            self.db.total_changes(),
            self.db
                .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?,
        );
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

    /// Runs f in one transaction (a savepoint when nested); rolls back when it fails.
    pub fn transaction<T, E: From<StoreError>>(
        &self,
        f: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let depth = self.tx_depth.get();
        let name = format!("skim_{depth}");
        let begin = if depth == 0 {
            "BEGIN".to_string()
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
                "INSERT INTO files (path, project, language, content_hash, merkle_hash) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (path) DO UPDATE SET project = excluded.project, language = excluded.language,
           content_hash = excluded.content_hash, merkle_hash = excluded.merkle_hash",
            )?
            .execute(params![f.path, f.project, f.language, f.content_hash, f.merkle_hash])?;
        Ok(())
    }

    pub fn upsert_symbol(&self, s: &SymbolFact) -> Result<()> {
        let rowid: i64 = self
            .db
            .prepare_cached(
                "INSERT INTO symbols (id, kind, name, file, start_line, start_col, end_line, end_col, exported, signature, body_hash, decorators)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, name = excluded.name, file = excluded.file,
           start_line = excluded.start_line, start_col = excluded.start_col, end_line = excluded.end_line,
           end_col = excluded.end_col, exported = excluded.exported, signature = excluded.signature,
           body_hash = excluded.body_hash, decorators = excluded.decorators
         RETURNING rowid",
            )?
            .query_row(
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
                    s.decorators.join(",")
                ],
                |r| r.get(0),
            )?;
        self.db
            .prepare_cached(
                "INSERT OR REPLACE INTO symbol_search (rowid, name, id) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![rowid, js::to_lower(&s.name), js::to_lower(&s.id)])?;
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
           WHERE s.rowid IN (SELECT rowid FROM symbol_search WHERE name GLOB :prefix UNION SELECT rowid FROM symbol_search WHERE id GLOB :infix)
             AND s.kind <> 'module' AND {SCOPE_FILTER}
           ORDER BY CASE WHEN ss.name = :q THEN 0 WHEN ss.name GLOB :prefix THEN 1 ELSE 2 END, s.id LIMIT :limit"
            ),
            &[(":q", &q), (":prefix", &prefix), (":infix", &infix), (":scope", &scope), (":scopeGlob", &sg), (":limit", &limit)],
        )
    }

    /// Symbols other than modules under scope whose name or qualified name is exactly name.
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
           WHERE s.rowid IN (SELECT rowid FROM symbols WHERE name = :name UNION SELECT rowid FROM symbol_search WHERE id GLOB :qualified)
             AND (s.name = :name OR substr(s.id, instr(s.id, '#') + 1) = :name) AND s.kind <> 'module' AND {SCOPE_FILTER}
           ORDER BY s.id LIMIT :limit"
            ),
            &[(":name", &name), (":qualified", &qualified), (":scope", &scope), (":scopeGlob", &sg), (":limit", &limit)],
        )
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
         ON CONFLICT (symbol_id, kind, detail) DO UPDATE SET retryable = excluded.retryable, {PROV_SET}"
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

    pub fn list_files(&self) -> Result<Vec<FileFact>> {
        let mut st = self
            .db
            .prepare_cached("SELECT * FROM files ORDER BY path")?;
        let rows = st.query_map([], to_file)?;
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
                "INSERT INTO file_stats (path, size, mtime_ms, checked_ms, deps_key, deps, interface_hash, facts_key) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (path) DO UPDATE SET size = excluded.size, mtime_ms = excluded.mtime_ms, checked_ms = excluded.checked_ms,
           deps_key = excluded.deps_key, deps = excluded.deps, interface_hash = excluded.interface_hash, facts_key = excluded.facts_key",
            )?
            .execute(params![s.path, s.size as i64, s.mtime_ms, s.checked_ms, s.deps_key, json_array(&s.deps), s.interface_hash, s.facts_key])?;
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

    fn edges_at(&self, column: &str, id: &str, kinds: Option<&[&str]>) -> Result<Vec<EdgeFact>> {
        let rows = match kinds {
            None => {
                let mut st = self.db.prepare_cached(&format!(
                    "SELECT * FROM edges WHERE {column} = ? {EDGE_ORDER}"
                ))?;
                st.query_map([id], to_edge)?
                    .collect::<rusqlite::Result<_>>()?
            }
            Some(k) => {
                let slots = Self::kind_slots(k);
                let mut st = self.db.prepare_cached(&format!("SELECT * FROM edges WHERE {column} = ? AND kind IN (?, ?, ?, ?, ?) {EDGE_ORDER}"))?;
                st.query_map(
                    params![id, slots[0], slots[1], slots[2], slots[3], slots[4]],
                    to_edge,
                )?
                .collect::<rusqlite::Result<_>>()?
            }
        };
        Ok(rows)
    }

    /// Edges from a symbol, of the given kinds (every kind when None).
    pub fn edges_from(&self, from_id: &str, kinds: Option<&[&str]>) -> Result<Vec<EdgeFact>> {
        self.edges_at("from_id", from_id, kinds)
    }

    /// Edges to a target, of the given kinds (every kind when None).
    pub fn edges_to(&self, to_id: &str, kinds: Option<&[&str]>) -> Result<Vec<EdgeFact>> {
        self.edges_at("to_id", to_id, kinds)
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
            "SELECT * FROM entry_points WHERE symbol_id = ?1 {ENTRY_ORDER}"
        ))?;
        let rows = st.query_map([symbol_id], to_entry)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_entry_points(&self) -> Result<Vec<EntryPointFact>> {
        let mut st = self
            .db
            .prepare_cached(&format!("SELECT * FROM entry_points {ENTRY_ORDER}"))?;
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
                    o.insert(n.clone(), cell(r.get_ref(i)?));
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

fn columns_of(db: &Connection) -> Result<Vec<(String, String)>> {
    SCHEMA_TABLES
        .iter()
        .map(|t| {
            let mut st = db.prepare(&format!("PRAGMA table_info({t})"))?;
            let names: Vec<String> = st
                .query_map([], |r| r.get::<_, String>("name"))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((t.to_string(), names.join(",")))
        })
        .collect()
}

fn indexes_of(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut st = db.prepare("SELECT name, sql FROM sqlite_master WHERE type IN ('index', 'trigger') AND sql IS NOT NULL ORDER BY name")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn init_schema(db: &Connection) -> Result<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let present: Vec<String> = {
        let mut st = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        st.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    if version == 0 && present.is_empty() {
        db.execute_batch(&format!("BEGIN;{DDL}COMMIT;"))?;
        return Ok(());
    }
    let missing: Vec<&str> = SCHEMA_TABLES
        .iter()
        .copied()
        .filter(|t| !present.iter().any(|p| p == t))
        .collect();
    let why = if version != SCHEMA_VERSION {
        Some(format!(
            "index schema version {version} does not match skim schema version {SCHEMA_VERSION}"
        ))
    } else if !missing.is_empty() {
        Some(format!(
            "index lacks table(s) {} of this skim build",
            missing.join(", ")
        ))
    } else {
        let scratch = Connection::open_in_memory()?;
        scratch.execute_batch(DDL)?;
        let want = columns_of(&scratch)?;
        let have = columns_of(db)?;
        let changed: Vec<&str> = want
            .iter()
            .zip(&have)
            .filter(|(a, b)| a.1 != b.1)
            .map(|(a, _)| a.0.as_str())
            .collect();
        if !changed.is_empty() {
            Some(format!(
                "index table(s) {} have other columns than this skim build",
                changed.join(", ")
            ))
        } else if indexes_of(db)? != indexes_of(&scratch)? {
            Some("index has other SQLite indexes or triggers than this skim build".to_string())
        } else {
            None
        }
    };
    match why {
        None => Ok(()),
        Some(w) => Err(StoreError::SchemaMismatch(format!(
            "{w}; delete the {SKIM_DIR} directory and re-run skim index"
        ))),
    }
}

/// Opens a database file (or ":memory:") and creates schema v1 when it is empty.
pub fn open_database(path: &str) -> Result<Store> {
    let db = if path == ":memory:" {
        Connection::open_in_memory()?
    } else {
        Connection::open(path)?
    };
    Store::new(db)
}

/// Opens <root>/.skim/skim.db, the one index of the workspace at root.
pub fn open(root: &str) -> Result<Store> {
    let dir = npath::join(&[root, SKIM_DIR]);
    fsx::mkdir_all(Path::new(&dir)).map_err(StoreError::Io)?;
    open_database(&npath::join(&[&dir, "skim.db"]))
}

#[allow(dead_code)]
fn _unused(_: Sql) {}

#[cfg(test)]
mod tests;
