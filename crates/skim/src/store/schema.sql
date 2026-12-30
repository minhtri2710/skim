
-- Workspace projects; name "" is the implicit single project at the workspace root.
CREATE TABLE projects (
  name TEXT PRIMARY KEY,
  path TEXT NOT NULL
) STRICT;

-- path is the logical path: join(project name, project-relative path).
CREATE TABLE files (
  path TEXT PRIMARY KEY,
  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
  language TEXT NOT NULL,
  content_hash TEXT NOT NULL,
  merkle_hash TEXT NOT NULL,
  -- whether its text holds a value that answers conceal, never which: only such files are read for their values
  secrets INTEGER NOT NULL CHECK (secrets IN (0,1)),
  -- whether a value was concealed in what is stored of it: such files are extracted again when a secret is gone
  concealed INTEGER NOT NULL CHECK (concealed IN (0,1))
) STRICT;
CREATE INDEX files_project ON files(project);

-- Stat cache of the indexed files: machine-local, not facts, so left out of dumps. A file whose size, mtime, ctime and
-- inode match and whose mtime is older than checked_ms by the racy margin skips reading, hashing and import resolution.
-- ctime and inode catch what size and mtime cannot: a rewrite that restores the mtime, a rename over the file.
-- deps (a JSON array) are the project files it depends on (resolved imports, and same-package files for the
-- tree-sitter languages) and what its imports lead to besides them, valid while deps_key (salt and file listing) is
-- unchanged and, for what no listing shows, resolved again on every run.
-- interface_hash is what other files can see of this one (its content for languages whose files see each other's
-- text), and facts_key hashes the file's own content with the interface hashes of everything it imports,
-- transitively: the file's facts are current while its facts_key is.
CREATE TABLE file_stats (
  path TEXT PRIMARY KEY REFERENCES files(path) ON DELETE CASCADE,
  size INTEGER NOT NULL,
  mtime_ms REAL NOT NULL,
  ctime_ms REAL NOT NULL,
  ino INTEGER NOT NULL,
  checked_ms REAL NOT NULL,
  deps_key TEXT NOT NULL,
  deps TEXT NOT NULL,
  interface_hash TEXT NOT NULL,
  facts_key TEXT NOT NULL
) STRICT;

-- The files that may declare secrets and are not indexed (.json, .yaml, .env, also one git ignores): machine-local, so
-- left out of dumps. A
-- file is read again under the rule of file_stats. secrets: whether it held a value concealed in every file when it was
-- last read, never which; unread: it cannot be read now. No content hash: one of a short .env would help to guess what
-- is in it.
CREATE TABLE other_files (
  path TEXT PRIMARY KEY,
  size INTEGER NOT NULL,
  mtime_ms REAL NOT NULL,
  ctime_ms REAL NOT NULL,
  ino INTEGER NOT NULL,
  checked_ms REAL NOT NULL,
  secrets INTEGER NOT NULL CHECK (secrets IN (0,1)),
  unread INTEGER NOT NULL CHECK (unread IN (0,1))
) STRICT;

-- Per-file results of the check phases that analyze one file at a time: machine-local, not facts, so left out of
-- dumps. A row is reused while input_hash (the phase's settings and the file's content or Merkle hash) is unchanged;
-- results is a JSON array. No foreign key: the scan phase covers files the index does not record.
CREATE TABLE check_cache (
  phase TEXT NOT NULL CHECK (phase IN ('taint','pattern','scan')),
  file TEXT NOT NULL,
  input_hash TEXT NOT NULL,
  results TEXT NOT NULL,
  PRIMARY KEY (phase, file)
) STRICT;

CREATE TABLE symbols (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  name TEXT NOT NULL,
  file TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
  start_line INTEGER NOT NULL,
  start_col INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  end_col INTEGER NOT NULL,
  exported INTEGER NOT NULL CHECK (exported IN (0,1)),
  signature TEXT NOT NULL,
  body_hash TEXT NOT NULL,
  -- comma-separated decorator, annotation or attribute names
  decorators TEXT NOT NULL,
  -- '' or, where a secret was concealed in the signature, SymbolFact::signature_mark of what it was: only compared
  concealed TEXT NOT NULL
) STRICT;
CREATE INDEX symbols_file ON symbols(file);
CREATE INDEX symbols_name ON symbols(name);
-- table and view symbols in id order: the links of every index read only these
CREATE INDEX symbols_tables ON symbols(id) WHERE kind IN ('table', 'view');

-- Symbol search: the lowercased (String.prototype.toLowerCase) name and id of every symbol, rowid = symbols.rowid,
-- written with the symbol (Store.upsertSymbol) and deleted with it. Trigrams answer prefix and substring GLOBs
-- without reading every symbol.
CREATE VIRTUAL TABLE symbol_search USING fts5(name, id, tokenize = 'trigram case_sensitive 1');
CREATE TRIGGER symbols_search_delete AFTER DELETE ON symbols BEGIN
  DELETE FROM symbol_search WHERE rowid = old.rowid;
  DELETE FROM symbol_text WHERE rowid = old.rowid;
END;

-- Ranked symbol search: the words (store::search::words) of every symbol's name, of its container and path, of its
-- signature and of the doc comment above it, rowid = symbols.rowid, written with the symbol and deleted with it.
-- Derived, never shown: answers rank by BM25 over it. A table that keeps its content, as deleting from a contentless
-- one (contentless_delete) leaves other BM25 statistics than a fresh index.
CREATE VIRTUAL TABLE symbol_text USING fts5(name, scope, signature, doc, tokenize = 'porter unicode61 remove_diacritics 2');

-- Prior of every symbol other than modules: round(ln(PageRank * N), 3) over the distinct calls and instantiates edges
-- between them (store::search::rank). Derived from the stored facts in the transaction that changes them.
CREATE TABLE symbol_rank (
  id TEXT PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
  prior REAL NOT NULL
) STRICT, WITHOUT ROWID;

-- to_id is deliberately not a foreign key: targets may be ext: ids or symbols of other files.
CREATE TABLE edges (
  from_id TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  to_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  -- comma-separated dependency types of an imports edge, '' for other kinds
  dependency_types TEXT NOT NULL,
  prov_source TEXT NOT NULL CHECK (prov_source IN ('ast','type','syntax','scope','lsp','declaration','scan','rule','decision','git')),
  prov_file TEXT NOT NULL,
  prov_start_line INTEGER NOT NULL,
  prov_end_line INTEGER NOT NULL,
  prov_confidence REAL NOT NULL CHECK (prov_confidence BETWEEN 0 AND 1),
  prov_detail TEXT NOT NULL,
  PRIMARY KEY (from_id, to_id, kind, prov_start_line)
) STRICT;
CREATE INDEX edges_from ON edges(from_id, kind);
CREATE INDEX edges_to ON edges(to_id, kind);
CREATE INDEX edges_kind ON edges(kind);
CREATE INDEX edges_prov_file ON edges(prov_file);

-- Occurrences of project symbols; from_id is the enclosing symbol, in the occurrence's file.
CREATE TABLE refs (
  from_id TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  to_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('call','read','write','type','import')),
  start_line INTEGER NOT NULL,
  start_col INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  end_col INTEGER NOT NULL,
  prov_source TEXT NOT NULL CHECK (prov_source IN ('ast','type','syntax','scope','lsp','declaration','scan','rule','decision','git')),
  prov_file TEXT NOT NULL,
  prov_start_line INTEGER NOT NULL,
  prov_end_line INTEGER NOT NULL,
  prov_confidence REAL NOT NULL CHECK (prov_confidence BETWEEN 0 AND 1),
  prov_detail TEXT NOT NULL,
  PRIMARY KEY (prov_file, start_line, start_col, to_id)
) STRICT;
CREATE INDEX refs_to ON refs(to_id);
-- the targets read by a computed member name: unused-member checks skip their classes (Store.ref_targets)
CREATE INDEX refs_dynamic ON refs(to_id) WHERE prov_detail = 'dynamic member access';
-- every foreign key's child column leads an index: deleting or (with deferred keys, while any violation is
-- outstanding) inserting a symbol looks up its children, a full scan of refs without this
CREATE INDEX refs_from ON refs(from_id);

CREATE TABLE effects (
  symbol_id TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  target TEXT NOT NULL,
  operation TEXT NOT NULL,
  idempotent INTEGER NOT NULL CHECK (idempotent IN (0,1)),
  -- comma-separated lowercased columns a SQL INSERT sets from bind parameters, '' otherwise
  columns TEXT NOT NULL,
  start_line INTEGER NOT NULL,
  start_col INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  end_col INTEGER NOT NULL,
  prov_source TEXT NOT NULL CHECK (prov_source IN ('ast','type','syntax','scope','lsp','declaration','scan','rule','decision','git')),
  prov_file TEXT NOT NULL,
  prov_start_line INTEGER NOT NULL,
  prov_end_line INTEGER NOT NULL,
  prov_confidence REAL NOT NULL CHECK (prov_confidence BETWEEN 0 AND 1),
  prov_detail TEXT NOT NULL,
  PRIMARY KEY (symbol_id, start_line, start_col, kind, target, operation)
) STRICT;

CREATE TABLE entry_points (
  symbol_id TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  retryable INTEGER NOT NULL CHECK (retryable IN (0,1)),
  detail TEXT NOT NULL,
  prov_source TEXT NOT NULL CHECK (prov_source IN ('ast','type','syntax','scope','lsp','declaration','scan','rule','decision','git')),
  prov_file TEXT NOT NULL,
  prov_start_line INTEGER NOT NULL,
  prov_end_line INTEGER NOT NULL,
  prov_confidence REAL NOT NULL CHECK (prov_confidence BETWEEN 0 AND 1),
  prov_detail TEXT NOT NULL,
  -- a row per registering file, so that one file dropping it leaves the other's
  PRIMARY KEY (symbol_id, kind, detail, prov_file)
) STRICT;

-- Services and routes are rebuilt for the whole workspace on every index, with the link edges.
CREATE TABLE services (
  name TEXT PRIMARY KEY,
  dir TEXT NOT NULL,
  manifest TEXT NOT NULL
) STRICT;

-- Backstage Component entities of services; the API lists are JSON arrays of entity names.
CREATE TABLE components (
  service TEXT PRIMARY KEY REFERENCES services(name) ON DELETE CASCADE,
  owner TEXT NOT NULL,
  system TEXT NOT NULL,
  lifecycle TEXT NOT NULL,
  provides_apis TEXT NOT NULL,
  consumes_apis TEXT NOT NULL,
  prov_source TEXT NOT NULL CHECK (prov_source IN ('ast','type','syntax','scope','lsp','declaration','scan','rule','decision','git')),
  prov_file TEXT NOT NULL,
  prov_start_line INTEGER NOT NULL,
  prov_end_line INTEGER NOT NULL,
  prov_confidence REAL NOT NULL CHECK (prov_confidence BETWEEN 0 AND 1),
  prov_detail TEXT NOT NULL
) STRICT;

CREATE TABLE routes (
  service TEXT NOT NULL REFERENCES services(name) ON DELETE CASCADE,
  method TEXT NOT NULL,
  path TEXT NOT NULL,
  handler_id TEXT NOT NULL,
  api TEXT NOT NULL,
  deprecated INTEGER NOT NULL CHECK (deprecated IN (0,1)),
  schema_hash TEXT NOT NULL,
  prov_source TEXT NOT NULL CHECK (prov_source IN ('ast','type','syntax','scope','lsp','declaration','scan','rule','decision','git')),
  prov_file TEXT NOT NULL,
  prov_start_line INTEGER NOT NULL,
  prov_end_line INTEGER NOT NULL,
  prov_confidence REAL NOT NULL CHECK (prov_confidence BETWEEN 0 AND 1),
  prov_detail TEXT NOT NULL,
  PRIMARY KEY (service, method, path, prov_file, prov_start_line)
) STRICT;

-- Facts about the index as a whole: the digest of the links the last index wrote (see link::Links::key).
CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

CREATE TABLE findings (
  id TEXT PRIMARY KEY,
  rule_id TEXT NOT NULL,
  severity TEXT NOT NULL CHECK (severity IN ('error','warning','note')),
  message TEXT NOT NULL,
  file TEXT NOT NULL,
  start_line INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  evidence TEXT NOT NULL
) STRICT;
CREATE INDEX findings_rule ON findings(rule_id);

-- Verdicts are a cache keyed by finding id and input hash; they outlive finding replacement, so no FK.
CREATE TABLE verdicts (
  finding_id TEXT PRIMARY KEY,
  input_hash TEXT NOT NULL,
  model TEXT NOT NULL,
  verdict TEXT NOT NULL CHECK (verdict IN ('confirmed','rejected','uncertain')),
  probability REAL NOT NULL CHECK (probability BETWEEN 0 AND 1)
) STRICT;

PRAGMA user_version = 1;
