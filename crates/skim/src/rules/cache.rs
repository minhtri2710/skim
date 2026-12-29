//! Per-file results of one check phase (src/rules/cache.ts). A file's results are reused while its input hash is
//! unchanged: the phase's settings with the file's content hash, or its Merkle hash where results depend on the
//! files it imports. A phase that records which files an analysis read (taint) keeps their names with the row and one
//! digest of the keys they had then; the row is reused while the digest of their keys now matches: an edit to a file
//! the analysis never read leaves it alone. Rows of files the phase did not visit this run are dropped on save.
//! Another index of the project may know that a file has no result (empty_in, set_empty).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::scan::conceal::{Concealer, policy};
use crate::store::{CheckCacheRow, Store, StoreError};
use crate::workspace::Workspace;
use skim_core::js::{self, Value};
use skim_core::model::sha256;

/// Bump when a cached phase's output changes for unchanged input, so every file is analyzed again once.
const CHECK_CACHE_VERSION: u32 = 4;

/// Findings of a per-file phase, and the files it analyzed because their results were not cached.
#[derive(Debug, Default)]
pub struct PhaseFindings<T> {
    pub findings: Vec<T>,
    pub analyzed: Vec<String>,
}

/// One digest of the keys files have: None when one of them has none (it was removed).
fn digest<'a>(
    names: impl Iterator<Item = &'a str>,
    keys: &HashMap<String, String>,
) -> Option<String> {
    let mut text = String::new();
    for f in names {
        text.push_str(f);
        text.push('\0');
        text.push_str(keys.get(f)?);
        text.push('\n');
    }
    Some(sha256(&text))
}

pub struct CheckCache<'s> {
    ws: &'s Workspace,
    store: &'s Store,
    phase: &'static str,
    key: String,
    rows: HashMap<String, (String, String)>,
    /// Row files in the store's order (by file).
    order: Vec<String>,
    visited: HashSet<String>,
    /// File, input hash, the header of its row and its results.
    fresh: Vec<(String, String, String, Vec<Value>)>,
    /// Files whose results were computed this run, in visiting order.
    pub analyzed: Vec<String>,
}

impl<'s> CheckCache<'s> {
    /// settings: the JSON value of the phase's settings (JSON.stringify([version, settings]) keys the cache).
    pub fn new(
        ws: &'s Workspace,
        store: &'s Store,
        phase: &'static str,
        settings: &Value,
    ) -> Result<Self, String> {
        let key = sha256(&format!(
            "[{CHECK_CACHE_VERSION},{},{}]",
            settings.to_json(),
            js::quote(&policy(ws))
        ));
        let mut rows = HashMap::new();
        let mut order = Vec::new();
        for r in store.list_check_cache(phase).map_err(|e| e.to_string())? {
            order.push(r.file.clone());
            rows.insert(r.file, (r.input_hash, r.results));
        }
        Ok(CheckCache {
            ws,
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
        self.get_reading(file, file_hash, &HashMap::new())
    }

    /// The cached results of a file whose analysis read other files: reused when its own hash is unchanged and every
    /// file it read has the hash current gives for it.
    pub fn get_reading(
        &mut self,
        file: &str,
        file_hash: &str,
        current: &HashMap<String, String>,
    ) -> Option<Vec<Value>> {
        self.visited.insert(file.to_string());
        let (_, body) = self.current(self.rows.get(file)?, file_hash, current)?;
        match js::parse_json(body) {
            Ok(Value::Array(a)) => Some(a),
            _ => None,
        }
    }

    /// The files a row's analysis read and its results as JSON, when it is of this hash and those files are as they were.
    fn current<'r>(
        &self,
        (hash, results): &'r (String, String),
        file_hash: &str,
        keys: &HashMap<String, String>,
    ) -> Option<(impl Iterator<Item = &'r str> + use<'r>, &'r str)> {
        if *hash != self.input_hash(file_hash) {
            return None;
        }
        // a row is two header lines, the digest and the tab-joined files read, then the results as JSON: the header is
        // checked without parsing them (a file name holding a tab or newline splits into names whose digest differs from the stored one: a miss, never a stale hit)
        let mut lines = results.splitn(3, '\n');
        let (stored, read, body) = (lines.next()?, lines.next()?, lines.next()?);
        let names = read.split('\t').filter(|f| !f.is_empty());
        (Some(stored) == digest(names.clone(), keys).as_deref()).then_some((names, body))
    }

    /// The files another index holds a row without results of, which is current there, each with the files its analysis
    /// read. A row with results is left out: it says what that index conceals, which may be more or less than this one.
    pub fn empty_in(&self, other: &Store) -> Result<HashMap<String, BTreeSet<String>>, StoreError> {
        let keys = other.facts_keys()?;
        let mut out = HashMap::new();
        for r in other.list_check_cache(self.phase)? {
            let row = (r.input_hash, r.results);
            let Some(key) = keys.get(&r.file) else {
                continue;
            };
            if let Some((read, "[]")) = self.current(&row, key, &keys) {
                out.insert(r.file, read.map(String::from).collect());
            }
        }
        Ok(out)
    }

    /// Stores that a file has no results, as another index knows (see empty_in): it was not analyzed.
    pub fn set_empty(
        &mut self,
        file: &str,
        file_hash: &str,
        read: &BTreeSet<String>,
        keys: &HashMap<String, String>,
    ) {
        self.set_reading(file, file_hash, read, keys, vec![]);
        self.analyzed.pop();
    }

    pub fn set(&mut self, file: &str, file_hash: &str, results: Vec<Value>) {
        self.set_reading(file, file_hash, &BTreeSet::new(), &HashMap::new(), results);
    }

    /// Stores the results of a file with the files its analysis read; keys are what they have now.
    pub fn set_reading(
        &mut self,
        file: &str,
        file_hash: &str,
        read: &BTreeSet<String>,
        keys: &HashMap<String, String>,
        results: Vec<Value>,
    ) {
        self.visited.insert(file.to_string());
        self.analyzed.push(file.to_string());
        let hash = self.input_hash(file_hash);
        let digest = digest(read.iter().map(String::as_str), keys).unwrap_or_default();
        let read = read
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\t");
        let header = format!("{digest}\n{read}\n");
        self.fresh.push((file.to_string(), hash, header, results));
    }

    /// Writes what was computed, without the value of any secret.
    pub fn save(&self) -> Result<(), String> {
        let mut rows = Vec::with_capacity(self.fresh.len());
        let mut concealer = None;
        for (file, input_hash, header, results) in &self.fresh {
            let mut results = Value::Array(results.clone());
            if results.as_array().is_some_and(|r| !r.is_empty()) {
                if concealer.is_none() {
                    concealer = Some(Concealer::over(self.ws, self.store)?);
                }
                let c = concealer.as_ref().expect("made above");
                results = c.stored(file, &results)?;
            }
            rows.push(CheckCacheRow {
                file: file.clone(),
                input_hash: input_hash.clone(),
                results: format!("{header}{}", results.to_json()),
            });
        }
        self.store
            .transaction(|| -> Result<(), StoreError> {
                for row in &rows {
                    self.store.upsert_check_cache(self.phase, row)?;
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
