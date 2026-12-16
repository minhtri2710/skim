//! skim.workspace.yaml: projects analyzed into one index, logical paths, and file discovery.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::{self, RulesConfig};
use crate::js::{self, Object, Value};
use crate::jsre::JsRegex;
use crate::zod::{self, Issue};
use crate::{fsx, npath};

pub const WORKSPACE_FILE: &str = "skim.workspace.yaml";

/// Directories a walk outside git never enters.
const WALK_SKIP: &[&str] = &[
    ".git",
    "node_modules",
    ".skim",
    "dist",
    "build",
    "vendor",
    "target",
];
/// Path segments that are never project files, even when git tracks them.
const NEVER: &[&str] = &["node_modules", ".skim"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceProject {
    /// "" for the implicit single project; otherwise the configured name.
    pub name: String,
    /// The configured path as written (posix), "." for the implicit project.
    pub path: String,
    /// Absolute real path of the project directory.
    pub root: String,
    /// Logical path prefix of its files: "" or "<name>/".
    pub prefix: String,
}

impl WorkspaceProject {
    pub fn abs_path(&self, relative: &str) -> String {
        npath::join(&[&self.root, relative])
    }
}

#[derive(Clone, Debug)]
pub struct Workspace {
    pub root: String,
    /// Sorted by name.
    pub projects: Vec<WorkspaceProject>,
    pub config: RulesConfig,
    /// Hosts by service name from skim.workspace.yaml, in the file's key order.
    pub service_hosts: Vec<(String, Vec<String>)>,
    discovered: DiscoveredFiles,
}

/// The files each project had when the index last discovered them, so one command lists them once. A clone starts
/// empty: it is a different workspace load.
#[derive(Debug, Default)]
struct DiscoveredFiles(std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>);

impl Clone for DiscoveredFiles {
    fn clone(&self) -> Self {
        DiscoveredFiles::default()
    }
}

/// Project-relative posix path of an absolute path, or None when outside the directory.
fn inside(dir: &str, path: &str) -> Option<String> {
    let rel = npath::relative(dir, path);
    (!(rel == ".." || rel.starts_with("../") || npath::is_absolute(&rel))).then_some(rel)
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn read_workspace_file(root: &str) -> Result<Option<Value>, String> {
    let file = npath::join(&[root, WORKSPACE_FILE]);
    if !Path::new(&file).exists() {
        return Ok(None);
    }
    let raw = crate::yaml::parse(&fsx::read_utf8(Path::new(&file))?)?;
    let raw = if raw == Value::Null {
        Value::Object(Object::new())
    } else {
        raw
    };
    zod::safe_parse(&config::workspace_file_schema(), Some(raw))
        .map(Some)
        .map_err(|issues| {
            format!(
                "invalid {WORKSPACE_FILE}:\n{}",
                issues
                    .iter()
                    .map(Issue::line)
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        })
}

fn is_dir(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

/// Loads the workspace at root: <root>/skim.workspace.yaml, or the implicit workspace of one project "" at ".".
pub fn load_workspace(root_dir: &str) -> Result<Workspace, String> {
    let root = path_str(&fsx::realpath(Path::new(root_dir))?);
    let file = read_workspace_file(&root)?;
    let declared: Vec<(String, String)> = match &file {
        Some(v) => v
            .as_object()
            .and_then(|o| o.get("projects"))
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .map(|p| {
                let o = p.as_object().unwrap();
                (
                    o.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    o.get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect(),
        None => vec![(String::new(), ".".into())],
    };
    let mut projects = Vec::new();
    for (name, path) in declared {
        let dir = npath::resolve(&[&root, &path]);
        if !is_dir(&dir) {
            return Err(format!(
                "{WORKSPACE_FILE}: project \"{name}\" path {path} is not a directory"
            ));
        }
        let real = path_str(&fsx::realpath(Path::new(&dir))?);
        let prefix = if name.is_empty() {
            String::new()
        } else {
            format!("{name}/")
        };
        projects.push(WorkspaceProject {
            name,
            path,
            root: real,
            prefix,
        });
    }
    projects.sort_by(|a, b| js::cmp_utf16(&a.name, &b.name));
    for a in &projects {
        for b in &projects {
            if !std::ptr::eq(a, b) && inside(&a.root, &b.root).is_some() {
                return Err(format!(
                    "{WORKSPACE_FILE}: project \"{}\" ({}) lies inside project \"{}\" ({}); project directories must not nest",
                    b.name, b.path, a.name, a.path
                ));
            }
        }
    }
    let config = config::load_rules_config(Path::new(&root))?;
    let service_hosts = file
        .as_ref()
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("services"))
        .and_then(Value::as_object)
        .map(|s| {
            s.iter()
                .map(|(k, v)| {
                    (
                        k,
                        v.as_array()
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|h| h.as_str().map(str::to_string))
                            .collect(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Workspace {
        root,
        projects,
        config,
        service_hosts,
        discovered: DiscoveredFiles::default(),
    })
}

impl Workspace {
    /// The project owning a logical path, or None.
    pub fn project_of(&self, logical: &str) -> Option<&WorkspaceProject> {
        self.projects
            .iter()
            .find(|p| p.prefix.is_empty() || logical.starts_with(&p.prefix))
    }

    /// Absolute path of a logical path; Err when no project owns it.
    pub fn abs_path(&self, logical: &str) -> Result<String, String> {
        let p = self
            .project_of(logical)
            .ok_or_else(|| format!("no workspace project owns {logical}"))?;
        Ok(npath::join(&[&p.root, &logical[p.prefix.len()..]]))
    }

    /// Logical path of an absolute path, or None when it lies outside every project.
    pub fn from_absolute(&self, path: &str) -> Option<String> {
        let mut candidates = vec![npath::resolve(&[path])];
        if Path::new(path).exists()
            && let Ok(r) = std::fs::canonicalize(path)
        {
            candidates.push(path_str(&r));
        }
        for c in &candidates {
            for p in &self.projects {
                if let Some(rel) = inside(&p.root, c) {
                    return Some(format!("{}{rel}", p.prefix));
                }
            }
        }
        None
    }

    pub fn service_hosts_map(&self) -> BTreeMap<String, Vec<String>> {
        self.service_hosts.iter().cloned().collect()
    }
}

fn git_files(dir: &str) -> Result<Option<Vec<String>>, String> {
    let probe = match Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) => o,
        Err(_) => return Ok(None),
    };
    if !probe.status.success() || String::from_utf8_lossy(&probe.stdout).trim() != "true" {
        return Ok(None);
    }
    let r = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !r.status.success() {
        return Err(format!(
            "git ls-files failed in {dir}: {}",
            String::from_utf8_lossy(&r.stderr).trim()
        ));
    }
    Ok(Some(
        js::utf8_lossy(&r.stdout)
            .split('\0')
            .filter(|f| !f.is_empty() && !f.ends_with('/'))
            .filter(|f| std::fs::metadata(npath::join(&[dir, f])).is_ok_and(|m| m.is_file()))
            .map(str::to_string)
            .collect(),
    ))
}

fn walk_files(dir: &str) -> Result<Vec<String>, String> {
    fn walk(abs: &str, rel: &str, out: &mut Vec<String>) -> Result<(), String> {
        let entries = std::fs::read_dir(abs)
            .map_err(|e| fsx::message(&e, "scandir", Some(Path::new(abs))))?;
        for entry in entries {
            let entry = entry.map_err(|e| fsx::message(&e, "scandir", Some(Path::new(abs))))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let child_abs = npath::join(&[abs, &name]);
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if !WALK_SKIP.contains(&name.as_str()) {
                    walk(&child_abs, &child_rel, out)?;
                }
            } else if ft.is_file()
                || (ft.is_symlink() && std::fs::metadata(&child_abs).is_ok_and(|m| m.is_file()))
            {
                out.push(child_rel);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    Ok(out)
}

/// Files of a project as sorted project-relative posix paths: inside a git work tree the tracked and
/// untracked-but-not-ignored files, otherwise a walk that skips build and dependency directories.
pub fn discover_files(ws: &Workspace, project: &WorkspaceProject) -> Result<Vec<String>, String> {
    let files = list_files(ws, project)?;
    ws.discovered
        .0
        .lock()
        .unwrap()
        .insert(project.name.clone(), files.clone());
    Ok(files)
}

/// The files the last discover_files of the project found, or a fresh discovery when there was none.
pub fn discovered_files(ws: &Workspace, project: &WorkspaceProject) -> Result<Vec<String>, String> {
    if let Some(files) = ws.discovered.0.lock().unwrap().get(&project.name) {
        return Ok(files.clone());
    }
    discover_files(ws, project)
}

fn list_files(ws: &Workspace, project: &WorkspaceProject) -> Result<Vec<String>, String> {
    let exclude: Vec<JsRegex> = ws
        .config
        .strings("exclude")
        .iter()
        .map(|r| JsRegex::new(r, ""))
        .collect::<Result<_, _>>()?;
    let files = match git_files(&project.root)? {
        Some(f) => f,
        None => walk_files(&project.root)?,
    };
    let mut files: Vec<String> = files
        .into_iter()
        .filter(|f| !f.split('/').any(|s| NEVER.contains(&s)))
        .filter(|f| {
            let logical = format!("{}{f}", project.prefix);
            !exclude.iter().any(|re| re.test(&logical))
        })
        .collect();
    js::sort_strings(&mut files);
    files.dedup();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;

    /// p.slice(dir.length), as the generator computed it.
    fn rel(dir: &str, p: &str) -> String {
        p.get(dir.len()..).unwrap_or_default().to_string()
    }

    fn run(sc: &Value) -> String {
        let o = sc.as_object().unwrap();
        let name = o.get("name").unwrap().as_str().unwrap();
        let tmp = TmpDir::new(&format!("wsg-{name}"));
        let dir = path_str(&std::fs::canonicalize(&tmp).unwrap());
        for (p, c) in o.get("files").unwrap().as_object().unwrap().iter() {
            let path = Path::new(&dir).join(&p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, c.as_str().unwrap()).unwrap();
        }
        for l in o.get("links").and_then(Value::as_array).unwrap_or_default() {
            let l = l.as_array().unwrap();
            std::os::unix::fs::symlink(
                l[0].as_str().unwrap(),
                Path::new(&dir).join(l[1].as_str().unwrap()),
            )
            .unwrap();
        }
        if let Some(g) = o.get("git").and_then(Value::as_object) {
            let git = |args: &[&str]| {
                Command::new("git")
                    .args(args)
                    .current_dir(&dir)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .output()
                    .unwrap();
            };
            git(&["init", "-q"]);
            if g.get("add") == Some(&Value::Bool(true)) {
                git(&["add", "-A"]);
            }
            for (p, c) in g
                .get("after")
                .and_then(Value::as_object)
                .map(|a| a.iter().collect::<Vec<_>>())
                .unwrap_or_default()
            {
                std::fs::write(Path::new(&dir).join(&p), c.as_str().unwrap()).unwrap();
            }
        }
        let root = match o.get("root").and_then(Value::as_str) {
            Some(r) => npath::join(&[&dir, r]),
            None => dir.clone(),
        };
        let probes: Vec<&str> = o
            .get("probes")
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        let out = match load_workspace(&root) {
            Err(m) => Value::String(format!("ERR {}", m.replace(&dir, "<D>"))),
            Ok(ws) => {
                let mut r = Object::new();
                r.insert("root".into(), Value::String(rel(&dir, &ws.root)));
                let projects = ws
                    .projects
                    .iter()
                    .map(|p| {
                        let mut po = Object::new();
                        po.insert("name".into(), Value::str(p.name.clone()));
                        po.insert("path".into(), Value::str(p.path.clone()));
                        po.insert("root".into(), Value::String(rel(&dir, &p.root)));
                        po.insert("prefix".into(), Value::str(p.prefix.clone()));
                        Value::Object(po)
                    })
                    .collect();
                r.insert("projects".into(), Value::Array(projects));
                r.insert(
                    "serviceHosts".into(),
                    Value::Object(
                        ws.service_hosts
                            .iter()
                            .map(|(k, v)| {
                                (
                                    k.clone(),
                                    Value::Array(v.iter().cloned().map(Value::String).collect()),
                                )
                            })
                            .collect(),
                    ),
                );
                let files = ws
                    .projects
                    .iter()
                    .map(|p| match discover_files(&ws, p) {
                        Ok(f) => Value::Array(f.into_iter().map(Value::String).collect()),
                        Err(m) => Value::String(format!("ERR {}", m.replace(&dir, "<D>"))),
                    })
                    .collect();
                r.insert("files".into(), Value::Array(files));
                let from: Vec<Value> = probes
                    .iter()
                    .map(|p| {
                        ws.from_absolute(&npath::join(&[&root, p]))
                            .map_or(Value::Null, Value::String)
                    })
                    .collect();
                r.insert("fromAbsolute".into(), Value::Array(from));
                let abs: Vec<Value> = probes
                    .iter()
                    .map(|p| match ws.abs_path(p) {
                        Ok(a) => Value::String(rel(&dir, &a)),
                        Err(m) => Value::String(format!("ERR {m}")),
                    })
                    .collect();
                r.insert("absPath".into(), Value::Array(abs));
                Value::Object(r)
            }
        };
        out.to_json()
    }

    /// Workspaces on disk and the reference's loadWorkspace/discoverFiles/fromAbsolute/absPath results
    /// (tests/fixtures/workspaces.json; paths relative to the temp dir, which errors show as <D>).
    #[test]
    fn workspaces_match_reference() {
        let cases = js::parse_json(include_str!("../tests/fixtures/workspaces.json")).unwrap();
        let mut failures = Vec::new();
        for sc in cases.as_array().unwrap() {
            let want = sc.as_object().unwrap().get("expected").unwrap().to_json();
            let got = run(sc);
            if got != want {
                failures.push(format!(
                    "{}\n want={want}\n  got={got}",
                    sc.as_object()
                        .unwrap()
                        .get("name")
                        .unwrap()
                        .as_str()
                        .unwrap()
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
