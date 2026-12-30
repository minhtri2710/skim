//! package.json metadata read from disk (src/extract/manifests.ts).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::npath;
use crate::reads::Reads;
use crate::workspace::Workspace;
use skim_core::js::{self, Object, Value};

/// The nearest package.json of a file, by the dependency field that declares each package.
#[derive(Clone, Debug)]
pub struct Manifest {
    /// Workspace-relative path of the package.json.
    pub path: String,
    pub dependencies: HashSet<String>,
    pub dev_dependencies: HashSet<String>,
    pub optional_dependencies: HashSet<String>,
    pub peer_dependencies: HashSet<String>,
    pub bundled_dependencies: HashSet<String>,
}

#[derive(Clone, Debug)]
pub struct Installed {
    pub dir: String,
    pub json: Object,
}

fn keys_of(json: &Object, field: &str) -> HashSet<String> {
    match json.get(field) {
        Some(Value::Object(o)) => o.keys().into_iter().collect(),
        Some(Value::Array(a)) => (0..a.len()).map(|i| i.to_string()).collect(),
        _ => HashSet::new(),
    }
}

fn bundled_of(json: &Object) -> HashSet<String> {
    let v = match json.get("bundleDependencies") {
        None | Some(Value::Null) => json.get("bundledDependencies"),
        x => x,
    };
    match v {
        Some(Value::Bool(true)) => keys_of(json, "dependencies"),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => HashSet::new(),
    }
}

/// A JSON object file, or None when it is missing, unreadable, not JSON or not an object.
pub fn read_json(path: &str) -> Option<Object> {
    read_json_noting(path, None)
}

fn read_json_noting(path: &str, reads: Option<&Reads>) -> Option<Object> {
    let text = crate::fsx::read_utf8(Path::new(path)).ok();
    if let Some(r) = reads {
        match &text {
            Some(t) => r.text(path, t),
            None => r.missing(path),
        }
    }
    let text = text?;
    match js::parse_json(&text).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// Packages that resolve to the platform, not to node_modules: node:fs, bun:test, bun.
pub fn is_core_package(pkg: &str) -> bool {
    pkg.contains(':') || pkg == "bun"
}

/// Package metadata read from disk, bounded by the workspace root (or the project root when it lies outside).
pub struct ManifestIndex<'w> {
    ws: &'w Workspace,
    manifests: RefCell<HashMap<String, Option<Manifest>>>,
    installed: RefCell<HashMap<String, Option<Installed>>>,
    reads: Option<Arc<Reads>>,
}

impl<'w> ManifestIndex<'w> {
    pub fn new(ws: &'w Workspace) -> Self {
        ManifestIndex {
            ws,
            manifests: RefCell::new(HashMap::new()),
            installed: RefCell::new(HashMap::new()),
            reads: None,
        }
    }

    /// Notes the manifests manifest_of reads.
    pub fn noting(mut self, reads: Arc<Reads>) -> Self {
        self.reads = Some(reads);
        self
    }

    /// Directories from the file's directory up to and including the bound.
    fn ancestors(&self, file: &str) -> Result<Vec<String>, String> {
        let abs = self.ws.abs_path(file)?;
        let in_workspace = !npath::relative(&self.ws.root, &abs).starts_with("..");
        let bound = if in_workspace {
            self.ws.root.clone()
        } else {
            self.ws.project_of(file).unwrap().root.clone()
        };
        let mut out = Vec::new();
        let mut dir = npath::dirname(&abs);
        loop {
            out.push(dir.clone());
            let up = npath::dirname(&dir);
            if dir == bound || up == dir {
                return Ok(out);
            }
            dir = up;
        }
    }

    /// Absolute paths of the package.json files in and above a project's root, up to the bound.
    pub fn root_manifests(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .ancestors(&format!("{prefix}package.json"))?
            .into_iter()
            .map(|d| npath::join(&[&d, "package.json"]))
            .filter(|p| Path::new(p).exists())
            .collect())
    }

    pub fn manifest_of(&self, file: &str) -> Result<Option<Manifest>, String> {
        for dir in self.ancestors(file)? {
            if !self.manifests.borrow().contains_key(&dir) {
                let pj = npath::join(&[&dir, "package.json"]);
                let m = read_json_noting(&pj, self.reads.as_deref()).map(|json| Manifest {
                    path: npath::relative(&self.ws.root, &pj),
                    dependencies: keys_of(&json, "dependencies"),
                    dev_dependencies: keys_of(&json, "devDependencies"),
                    optional_dependencies: keys_of(&json, "optionalDependencies"),
                    peer_dependencies: keys_of(&json, "peerDependencies"),
                    bundled_dependencies: bundled_of(&json),
                });
                self.manifests.borrow_mut().insert(dir.clone(), m);
            }
            if let Some(m) = self.manifests.borrow().get(&dir).cloned().flatten() {
                return Ok(Some(m));
            }
        }
        Ok(None)
    }

    /// The package as node resolves it from the file: the nearest node_modules/<pkg>/package.json.
    pub fn installed_from(&self, file: &str, pkg: &str) -> Result<Option<Installed>, String> {
        for dir in self.ancestors(file)? {
            let pdir = npath::join(&[&dir, "node_modules", pkg]);
            if !self.installed.borrow().contains_key(&pdir) {
                let hit = read_json(&npath::join(&[&pdir, "package.json"])).map(|json| Installed {
                    dir: pdir.clone(),
                    json,
                });
                self.installed.borrow_mut().insert(pdir.clone(), hit);
            }
            if let Some(hit) = self.installed.borrow().get(&pdir).cloned().flatten() {
                return Ok(Some(hit));
            }
        }
        Ok(None)
    }

    /// Dependency types of an external package imported from a file.
    pub fn package_types(&self, file: &str, pkg: &str) -> Result<Vec<&'static str>, String> {
        if is_core_package(pkg) {
            return Ok(vec!["core"]);
        }
        let Some(m) = self.manifest_of(file)? else {
            return Ok(vec!["npm-unknown"]);
        };
        let mut out = Vec::new();
        for (set, name) in [
            (&m.dependencies, "npm"),
            (&m.dev_dependencies, "npm-dev"),
            (&m.optional_dependencies, "npm-optional"),
            (&m.peer_dependencies, "npm-peer"),
            (&m.bundled_dependencies, "npm-bundled"),
        ] {
            if set.contains(pkg) {
                out.push(name);
            }
        }
        if out.is_empty() {
            out.push("npm-no-pkg");
        }
        Ok(out)
    }
}
