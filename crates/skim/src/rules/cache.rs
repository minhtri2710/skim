//! Per-file results of one check phase (src/rules/cache.ts). A file's results are reused while its input hash is
//! unchanged: the phase's settings with the file's content hash, or its Merkle hash where results depend on the
//! files it imports. Rows of files the phase did not visit this run are dropped on save.

use std::collections::{HashMap, HashSet};

use crate::js::{self, Value};
use crate::model::sha256;
use crate::store::{CheckCacheRow, Store};

/// Bump when a cached phase's output changes for unchanged input, so every file is analyzed again once.
const CHECK_CACHE_VERSION: u32 = 2;

/// Findings of a per-file phase, and the files it analyzed because their results were not cached.
#[derive(Debug, Default)]
pub struct PhaseFindings<T> {
    pub findings: Vec<T>,
    pub analyzed: Vec<String>,
}

pub struct CheckCache<'s> {
    store: &'s Store,
    phase: &'static str,
    key: String,
    rows: HashMap<String, (String, String)>,
    /// Row files in the store's order (by file).
    order: Vec<String>,
    visited: HashSet<String>,
    fresh: Vec<(String, String, String)>,
    /// Files whose results were computed this run, in visiting order.
    pub analyzed: Vec<String>,
}

impl<'s> CheckCache<'s> {
    /// settings: the JSON value of the phase's settings (JSON.stringify([version, settings]) keys the cache).
    pub fn new(store: &'s Store, phase: &'static str, settings: &Value) -> Result<Self, String> {
        let key = sha256(&format!("[{CHECK_CACHE_VERSION},{}]", settings.to_json()));
        let mut rows = HashMap::new();
        let mut order = Vec::new();
        for r in store.list_check_cache(phase).map_err(|e| e.to_string())? {
            order.push(r.file.clone());
            rows.insert(r.file, (r.input_hash, r.results));
        }
        Ok(CheckCache {
            store,
            phase,
            key,
            rows,
            order,
            visited: HashSet::new(),
            fresh: Vec::new(),
            analyzed: Vec::new(),
        })
    }

    fn input_hash(&self, file_hash: &str) -> String {
        sha256(&format!("{}:{file_hash}", self.key))
    }

    /// The cached results of a file, or None when they must be computed (and set).
    pub fn get(&mut self, file: &str, file_hash: &str) -> Option<Vec<Value>> {
        self.visited.insert(file.to_string());
        let (hash, results) = self.rows.get(file)?;
        if *hash != self.input_hash(file_hash) {
            return None;
        }
        match js::parse_json(results) {
            Ok(Value::Array(a)) => Some(a),
            _ => None,
        }
    }

    pub fn set(&mut self, file: &str, file_hash: &str, results: Vec<Value>) {
        self.visited.insert(file.to_string());
        self.analyzed.push(file.to_string());
        let hash = self.input_hash(file_hash);
        self.fresh
            .push((file.to_string(), hash, Value::Array(results).to_json()));
    }

    pub fn save(&self) -> Result<(), String> {
        self.store
            .transaction(|| -> Result<(), crate::store::StoreError> {
                for (file, input_hash, results) in &self.fresh {
                    self.store.upsert_check_cache(
                        self.phase,
                        &CheckCacheRow {
                            file: file.clone(),
                            input_hash: input_hash.clone(),
                            results: results.clone(),
                        },
                    )?;
                }
                for file in &self.order {
                    if !self.visited.contains(file) {
                        self.store.delete_check_cache(self.phase, file)?;
                    }
                }
                Ok(())
            })
            .map_err(|e| e.to_string())
    }
}
