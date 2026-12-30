//! What the analysis of a project really read: facts are written only if these are the texts their keys name.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Mutex;

use skim_core::model::sha256;

/// Stands for the hash of a file that was not the same each time it was looked at: no content hash is this.
pub const CHANGED: &str = "changed while read";

pub struct Reads {
    /// The project directory with a slash at its end.
    root: String,
    /// The hash of each file read, by absolute path; None for one looked for and not found.
    files: Mutex<HashMap<String, Option<String>>>,
    /// Directories looked for and not found.
    lost_dirs: Mutex<BTreeSet<String>>,
    /// Where each package directory in node_modules that is a link out of it leads.
    linked: Mutex<HashMap<String, Option<String>>>,
}

impl Reads {
    pub fn new(root: &str) -> Reads {
        Reads {
            root: format!("{}/", root.trim_end_matches('/')),
            files: Mutex::default(),
            lost_dirs: Mutex::default(),
            linked: Mutex::default(),
        }
    }

    /// The part of a path that says whether it is in node_modules: a project can itself lie in one.
    fn judged<'a>(&self, path: &'a str) -> &'a str {
        if path.starts_with(&self.root) {
            &path[self.root.len() - 1..]
        } else {
            path
        }
    }

    pub fn in_node_modules(&self, path: &str) -> bool {
        self.judged(path).split('/').any(|s| s == "node_modules")
    }

    /// The path a key names a file by: a linked package is named by its real path, and a file that really is in
    /// node_modules by none.
    fn named_path(&self, path: &str) -> Option<String> {
        if !self.in_node_modules(path) {
            return Some(path.to_string());
        }
        const DIR: &str = "/node_modules/";
        let name = path.len() - self.judged(path).len() + self.judged(path).rfind(DIR)? + DIR.len();
        let parts = if path[name..].starts_with('@') { 2 } else { 1 };
        let end = path[name..]
            .match_indices('/')
            .nth(parts - 1)
            .map_or(path.len(), |(i, _)| name + i);
        let (package, rest) = path.split_at(end);
        let mut linked = self.linked.lock().unwrap();
        let real = linked.entry(package.to_string()).or_insert_with(|| {
            let real = std::fs::canonicalize(package).ok()?;
            Some(real.to_string_lossy().into_owned()).filter(|r| !self.in_node_modules(r))
        });
        real.as_ref().map(|r| format!("{r}{rest}"))
    }

    fn note(&self, path: String, hash: Option<String>) {
        self.files
            .lock()
            .unwrap()
            .entry(path)
            .and_modify(|h| {
                if *h != hash {
                    *h = Some(CHANGED.to_string());
                }
            })
            .or_insert(hash);
    }

    /// A file was read. The sources of packages in node_modules are not hashed: no key names them, but it names the
    /// configs there that others extend.
    pub fn text(&self, path: &str, text: &str) {
        let named = self.named_path(path);
        let itself = named.as_deref() == Some(path);
        let config = !itself && path.ends_with(".json");
        if named.is_none() && !config {
            return;
        }
        let hash = sha256(text);
        if config {
            self.note(path.to_string(), Some(hash.clone()));
        }
        if let Some(p) = named {
            self.note(p, Some(hash));
        }
    }

    pub fn missing(&self, path: &str) {
        if let Some(p) = self.named_path(path) {
            self.note(p, None);
        }
    }

    pub fn missing_dir(&self, path: &str) {
        if let Some(p) = self.named_path(path) {
            self.lost_dirs.lock().unwrap().insert(p);
        }
    }

    /// The hash of a file read.
    pub fn hash(&self, path: &str) -> Option<String> {
        self.files.lock().unwrap().get(path).cloned().flatten()
    }

    /// Every file read, with its hash.
    pub fn texts(&self) -> Vec<(String, String)> {
        let files = self.files.lock().unwrap();
        files
            .iter()
            .filter_map(|(p, h)| Some((p.clone(), h.clone()?)))
            .collect()
    }

    /// Whether a file was read with another text than the one named (empty: it could not be read), or one that is named
    /// was not found.
    pub fn differ(&self, named: &std::collections::BTreeMap<String, String>) -> bool {
        let files = self.files.lock().unwrap();
        let other = files.iter().any(|(path, hash)| {
            named
                .get(path)
                .is_some_and(|n| n != hash.as_deref().unwrap_or_default())
        });
        other
            || self.lost_dirs.lock().unwrap().iter().any(|d| {
                let below = format!("{d}/");
                named
                    .range(below.clone()..)
                    .take_while(|(p, _)| p.starts_with(&below))
                    .any(|(_, hash)| !hash.is_empty())
            })
    }
}

/// Whether a path, or a directory on the way to it that is not also one to root, is gone or was changed or put in its
/// place after a time in ms. No user call sets a ctime back, and a rename sets that of what it moves.
pub fn touched_since(path: &str, root: &str, since: f64) -> bool {
    Path::new(path)
        .ancestors()
        .take_while(|p| !Path::new(root).starts_with(p))
        .any(|p| {
            let old = |m: std::io::Result<std::fs::Metadata>| {
                m.is_ok_and(|m| crate::fsx::ctime_ms(&m) < since)
            };
            !old(std::fs::symlink_metadata(p)) || !old(std::fs::metadata(p))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A file read with two texts is of neither, whichever of them the key names.
    #[test]
    fn a_file_read_with_two_texts_differs_from_both() {
        let reads = Reads::new("/w");
        let named = |text| BTreeMap::from([("/w/a.ts".to_string(), sha256(text))]);
        reads.text("/w/a.ts", "one");
        assert!(!reads.differ(&named("one")) && reads.differ(&named("two")));
        reads.text("/w/a.ts", "two");
        assert!(reads.differ(&named("one")) && reads.differ(&named("two")));
    }
}
