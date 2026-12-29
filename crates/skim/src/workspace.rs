//! skim.workspace.yaml: projects analyzed into one index, logical paths, and file discovery.

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::input::{Input, diagnostic};
use crate::config::{self, RulesConfig};
use crate::scan::secrets::is_env_file;
use crate::{fsx, npath};
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;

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
pub const NEVER: &[&str] = &["node_modules", ".skim"];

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
    /// For a revision of another workspace: what that one conceals, in place of what this one would.
    pub concealing: Option<Concealing>,
    discovered: DiscoveredFiles,
}

/// What a workspace conceals: by its settings, and the values its own files hold.
#[derive(Clone, Debug)]
pub struct Concealing {
    pub config: RulesConfig,
    pub values: Vec<String>,
}

/// What a listing of a project finds, as sorted project-relative posix paths.
#[derive(Clone, Debug, Default)]
struct Listing {
    files: Vec<String>,
    /// Env files that are none of files, as git ignores them or they link out of the project. Only the concealing of
    /// secrets may ask for them.
    env: Vec<String>,
}

/// The files each project had when the index last discovered them, so one command lists them once. A clone starts
/// empty: it is a different workspace load.
#[derive(Debug, Default)]
struct DiscoveredFiles(std::sync::Mutex<std::collections::HashMap<String, Listing>>);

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

#[derive(Default)]
struct WorkspaceFile {
    projects: Vec<Project>,
    services: Vec<(String, Vec<String>)>,
}

#[derive(Default)]
struct Project {
    name: String,
    path: String,
}

fn project(i: &mut Input) -> Project {
    i.object(|i| Project {
        name: i.field("name", |i| {
            let s = i.string();
            if !i.malformed
                && !(s.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
            {
                i.error("use letters, digits, '.', '_' or '-', starting with a letter or digit")
            }
            s
        }),
        path: i.field("path", |i| i.text()),
    })
}

fn workspace_file(i: &mut Input) -> WorkspaceFile {
    let file = i.object(|i| WorkspaceFile {
        projects: i.field("projects", |i| i.nonempty_list(project)),
        services: i
            .optional("services", |i| i.record(|_, i| i.list(|i| i.text())))
            .unwrap_or_default(),
    });
    if !i.malformed {
        let mut seen = std::collections::HashSet::new();
        for (index, p) in file.projects.iter().enumerate() {
            if !seen.insert(&p.name) {
                i.at(
                    &format!("projects.{index}.name"),
                    format!("duplicate project name \"{}\"", p.name),
                );
            }
        }
    }
    file
}

fn read_workspace_file(root: &str) -> Result<WorkspaceFile, String> {
    let file = npath::join(&[root, WORKSPACE_FILE]);
    if !Path::new(&file).exists() {
        return Ok(WorkspaceFile {
            projects: vec![Project {
                name: String::new(),
                path: ".".into(),
            }],
            services: vec![],
        });
    }
    let raw = skim_core::yaml::parse(&fsx::read_utf8(Path::new(&file))?)?;
    let raw = if raw == Value::Null {
        Value::Object(Object::new())
    } else {
        raw
    };
    Input::read(&raw, workspace_file).map_err(|e| diagnostic(WORKSPACE_FILE, e))
}

fn is_dir(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

/// Loads the workspace at root: <root>/skim.workspace.yaml, or the implicit workspace of one project "" at ".".
/// An error quotes the text of either file, so it is concealed.
pub fn load_workspace(root_dir: &str) -> Result<Workspace, String> {
    read_workspace(root_dir).map_err(|e| crate::scan::conceal::redact_secrets(&e, &[]))
}

fn read_workspace(root_dir: &str) -> Result<Workspace, String> {
    let root = path_str(&fsx::realpath(Path::new(root_dir))?);
    let WorkspaceFile {
        projects: declared,
        services: service_hosts,
    } = read_workspace_file(&root)?;
    let mut projects = Vec::new();
    for Project { name, path } in declared {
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
    Ok(Workspace {
        root,
        projects,
        config,
        service_hosts,
        concealing: None,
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

/// The files git lists in dir (tracked, and untracked but not ignored) and the env files it ignores, or None when dir is
/// not in a work tree. The git calls share one listing of the configuration (each listing is a git process).
fn git_files(dir: &str) -> Result<Option<Listing>, String> {
    use crate::git::{GitError, Hardened};
    let Ok(g) = Hardened::new(dir) else {
        return Ok(None);
    };
    if g.try_git(&["rev-parse", "--is-inside-work-tree"])
        .ok()
        .flatten()
        .as_deref()
        != Some("true")
    {
        return Ok(None);
    }
    let list = |which: &[&str]| -> Result<Vec<String>, String> {
        let args = [&["ls-files", "-z", "--others", "--exclude-standard"], which].concat();
        let out = g.git(&args).map_err(|e| match e {
            GitError::Failed(m) => format!(
                "git ls-files failed in {dir}: {}",
                m.split_once("failed: ").map_or(m.as_str(), |x| x.1)
            ),
            GitError::Spawn(m) => m,
        })?;
        Ok(out
            .split('\0')
            .filter(|f| !f.is_empty() && !f.ends_with('/'))
            .map(str::to_string)
            .collect())
    };
    // --directory: a directory ignored as a whole is one entry, so nothing walks node_modules or a build. A failure
    // fails as that of the other call does: without the env files their values would be stored
    let (files, ignored) = std::thread::scope(|s| {
        let ignored = s.spawn(|| list(&["--ignored", "--directory"]));
        (list(&["--cached"]), ignored.join().expect("no panic"))
    });
    let env = ignored?.into_iter().filter(|f| is_env_file(f)).collect();
    Ok(Some(Listing { files: files?, env }))
}

/// Whether a path is a symbolic link to something outside the project directory dir (its real path).
fn links_out(dir: &str, path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink())
        && std::fs::canonicalize(path).is_ok_and(|real| !real.starts_with(dir))
}

/// A regular file that is the path itself or, through symbolic links, a file inside the project directory dir (its
/// real path): a link out of the project is not a file of the workspace, so nothing outside it is indexed or shown.
fn contained_file(dir: &str, path: &str) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => true,
        Ok(m) if m.is_symlink() => std::fs::canonicalize(path).is_ok_and(|real| {
            real.starts_with(dir) && std::fs::metadata(&real).is_ok_and(|m| m.is_file())
        }),
        _ => false,
    }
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
            } else if ft.is_file() || ft.is_symlink() {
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
    Ok(discover(ws, project)?.files)
}

fn discover(ws: &Workspace, project: &WorkspaceProject) -> Result<Listing, String> {
    let found = list_files(ws, project)?;
    ws.discovered
        .0
        .lock()
        .unwrap()
        .insert(project.name.clone(), found.clone());
    Ok(found)
}

/// The files the last discover_files of the project found, or a fresh discovery when there was none.
pub fn discovered_files(ws: &Workspace, project: &WorkspaceProject) -> Result<Vec<String>, String> {
    if let Some(found) = ws.discovered.0.lock().unwrap().get(&project.name) {
        return Ok(found.files.clone());
    }
    discover_files(ws, project)
}

/// The logical paths of the env files the same discovery found besides its files (see Listing::env): for the values
/// they declare, never to be listed, shown or scanned.
pub fn unlisted_env_files(ws: &Workspace) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for p in &ws.projects {
        let found = ws.discovered.0.lock().unwrap().get(&p.name).cloned();
        let found = found.map_or_else(|| discover(ws, p), Ok)?;
        out.extend(found.env.iter().map(|f| format!("{}{f}", p.prefix)));
    }
    Ok(out)
}

/// Whether a file of the workspace is a link out of its project.
pub fn leaves_project(ws: &Workspace, file: &str) -> bool {
    ws.project_of(file)
        .is_some_and(|p| links_out(&p.root, &p.abs_path(&file[p.prefix.len()..])))
}

fn list_files(ws: &Workspace, project: &WorkspaceProject) -> Result<Listing, String> {
    let exclude: Vec<JsRegex> = ws
        .config
        .strings("exclude")
        .iter()
        .map(|r| JsRegex::new(r, ""))
        .collect::<Result<_, _>>()?;
    let Listing { files, env } = match git_files(&project.root)? {
        Some(found) => found,
        None => Listing {
            files: walk_files(&project.root)?,
            env: Vec::new(),
        },
    };
    let wanted = |f: &String| {
        let logical = format!("{}{f}", project.prefix);
        !f.split('/').any(|s| NEVER.contains(&s)) && !exclude.iter().any(|re| re.test(&logical))
    };
    let abs = |f: &String| npath::join(&[&project.root, f]);
    let (files, others): (Vec<String>, Vec<String>) = files
        .into_iter()
        .filter(wanted)
        .partition(|f| contained_file(&project.root, &abs(f)));
    let linked = others
        .into_iter()
        .filter(|f| is_env_file(f) && links_out(&project.root, &abs(f)));
    let env = env.into_iter().filter(wanted).chain(linked).collect();
    let sorted = |mut v: Vec<String>| {
        js::sort_strings(&mut v);
        v.dedup();
        v
    };
    Ok(Listing {
        files: sorted(files),
        env: sorted(env),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;
    use std::process::Command;

    #[test]
    fn workspace_reports_all_invalid_names_hosts_and_duplicates_in_order() {
        let dir = TmpDir::new("workspace-invalid");
        std::fs::write(dir.join(WORKSPACE_FILE),
            "projects: [{name: '-x', path: ''}, {name: '-x', path: .}]\nservices: {api: ['']}\nunknown: true").unwrap();
        assert_eq!(
            load_workspace(dir.str()).unwrap_err(),
            r#"invalid skim.workspace.yaml:
  projects.0.name: use letters, digits, '.', '_' or '-', starting with a letter or digit
  projects.0.path: Too small: expected string to have >=1 characters
  projects.1.name: use letters, digits, '.', '_' or '-', starting with a letter or digit
  services.api.0: Too small: expected string to have >=1 characters
  (root): Unrecognized key: "unknown"
  projects.1.name: duplicate project name "-x""#
        );
    }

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
