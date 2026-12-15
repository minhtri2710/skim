//! Git revisions of the workspace: diffs as logical line ranges, and cached indexes of past revisions
//! (src/blast/git.ts).

use std::path::Path;

use crate::git::{GitError, Repo, git, try_git};
use crate::js;
use crate::model::sha256;
use crate::npath;
use crate::slice::graph::CallGraph;
use crate::store::{SKIM_DIR, Store, open_database};
use crate::workspace::{Workspace, load_workspace};

/// Maps repo-relative paths to workspace logical paths for the projects inside the repo.
pub struct PathMap {
    /// Repo-relative project directories ("" for the repo top), for git pathspecs.
    pub dirs: Vec<String>,
    projects: Vec<(String, String)>,
}

impl PathMap {
    pub fn to_logical(&self, repo_path: &str) -> Option<String> {
        for (prefix, dir) in &self.projects {
            if dir.is_empty() {
                return Some(format!("{prefix}{repo_path}"));
            }
            if let Some(rest) = repo_path.strip_prefix(&format!("{dir}/")) {
                return Some(format!("{prefix}{rest}"));
            }
        }
        None
    }

    /// Pathspec arguments limiting a git command to the workspace projects.
    pub fn scope(&self) -> Vec<&str> {
        if self.dirs.iter().any(|d| d.is_empty()) {
            vec![]
        } else {
            std::iter::once("--")
                .chain(self.dirs.iter().map(|d| d.as_str()))
                .collect()
        }
    }
}

pub fn path_map(ws: &Workspace, repo: &Repo) -> PathMap {
    let projects: Vec<(String, String)> = ws
        .projects
        .iter()
        .map(|p| {
            (
                p.prefix.clone(),
                npath::relative(&repo.top, &p.root)
                    .split('\\')
                    .collect::<Vec<_>>()
                    .join("/"),
            )
        })
        .filter(|(_, dir)| dir != ".." && !dir.starts_with("../"))
        .collect();
    PathMap {
        dirs: projects.iter().map(|p| p.1.clone()).collect(),
        projects,
    }
}

pub fn rev_parse(cwd: &str, rev: &str) -> Result<String, GitError> {
    try_git(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )?
    .ok_or_else(|| GitError::Failed(format!("unknown git revision \"{rev}\"")))
}

/// Untracked, not ignored files of the workspace projects inside the repo, as sorted logical paths.
pub fn untracked_files(repo: &Repo, paths: &PathMap) -> Result<Vec<String>, GitError> {
    let mut args = vec![
        "-c",
        "core.quotepath=off",
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
    ];
    args.extend(paths.scope());
    let mut out: Vec<String> = git(&repo.top, &args)?
        .split('\0')
        .filter(|f| !f.is_empty())
        .filter_map(|f| paths.to_logical(f))
        .collect();
    js::sort_strings(&mut out);
    Ok(out)
}

/// Default base: merge-base of HEAD with origin/main, else with main, else HEAD~1.
pub fn default_base(cwd: &str) -> Result<String, GitError> {
    for branch in ["origin/main", "main"] {
        if try_git(
            cwd,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{branch}^{{commit}}"),
            ],
        )?
        .is_none()
        {
            continue;
        }
        if let Some(base) = try_git(cwd, &["merge-base", "HEAD", branch])? {
            return Ok(base);
        }
    }
    rev_parse(cwd, "HEAD~1")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRange {
    pub start: i64,
    pub end: i64,
}

#[derive(Clone, Debug, Default)]
pub struct FileDiff {
    /// Logical path in the old revision; None for added files.
    pub old_path: Option<String>,
    /// Logical path in the new revision; None for deleted files.
    pub new_path: Option<String>,
    /// Changed line ranges in the old revision (deleted or replaced lines).
    pub old_ranges: Vec<LineRange>,
    /// Changed line ranges in the new revision (added or replaced lines).
    pub new_ranges: Vec<LineRange>,
}

/// Parses `git diff -U0 --no-renames` output into per-file changed ranges, with paths mapped to logical paths.
pub fn parse_diff(text: &str, to_logical: &dyn Fn(&str) -> Option<String>) -> Vec<FileDiff> {
    let mut out: Vec<FileDiff> = Vec::new();
    for raw in text.split('\n') {
        if raw.starts_with("diff --git ") {
            out.push(FileDiff::default());
        } else if let Some(cur) = out.last_mut() {
            if raw.starts_with("--- ") {
                cur.old_path = if raw == "--- /dev/null" {
                    None
                } else {
                    to_logical(&js::slice_utf16(raw, 6, usize::MAX))
                };
            } else if raw.starts_with("+++ ") {
                cur.new_path = if raw == "+++ /dev/null" {
                    None
                } else {
                    to_logical(&js::slice_utf16(raw, 6, usize::MAX))
                };
            } else if let Some(m) =
                crate::re!(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").exec(raw)
            {
                let n = |i: usize| js::parse_float(&m.get(i).unwrap_or_default()) as i64;
                let (old_start, old_count) = (n(1), if m.get(2).is_none() { 1 } else { n(2) });
                let (new_start, new_count) = (n(3), if m.get(4).is_none() { 1 } else { n(4) });
                if old_count > 0 {
                    cur.old_ranges.push(LineRange {
                        start: old_start,
                        end: old_start + old_count - 1,
                    });
                }
                // a pure deletion touches the line after which it happened
                cur.new_ranges.push(if new_count > 0 {
                    LineRange {
                        start: new_start,
                        end: new_start + new_count - 1,
                    }
                } else {
                    LineRange {
                        start: new_start.max(1),
                        end: new_start.max(1),
                    }
                });
            }
        }
    }
    out.into_iter()
        .filter(|d| d.old_path.is_some() || d.new_path.is_some())
        .collect()
}

/// A revision to analyze: a commit, the staged changes (the git index), or the working tree with untracked files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Revision {
    Commit(String),
    Staged,
    Worktree,
}

pub fn revision_label(rev: &Revision) -> String {
    match rev {
        Revision::Commit(sha) => sha.clone(),
        Revision::Staged => "staged changes".into(),
        Revision::Worktree => "working tree".into(),
    }
}

/// Largest line number of the reference (Number.MAX_SAFE_INTEGER).
pub const MAX_LINE: i64 = 9007199254740991;

/// Diff between base and head, limited to the workspace projects inside the repo.
pub fn diff(
    repo: &Repo,
    paths: &PathMap,
    base: &str,
    head: &Revision,
) -> Result<Vec<FileDiff>, GitError> {
    let range: Vec<&str> = match head {
        Revision::Commit(sha) => vec![base, sha],
        Revision::Staged => vec!["--cached", base],
        Revision::Worktree => vec![base],
    };
    let mut args = vec![
        "-c",
        "core.quotepath=off",
        "diff",
        "-U0",
        "--no-renames",
        "--no-color",
        "--no-ext-diff",
    ];
    args.extend(range);
    args.extend(paths.scope());
    let text = git(&repo.top, &args)?;
    let mut files = parse_diff(&text, &|p| paths.to_logical(p));
    if *head != Revision::Worktree {
        return Ok(files);
    }
    // the working tree diff omits untracked files: treat them as added
    for rel in untracked_files(repo, paths)? {
        files.push(FileDiff {
            old_path: None,
            new_path: Some(rel),
            old_ranges: vec![],
            new_ranges: vec![LineRange {
                start: 1,
                end: MAX_LINE,
            }],
        });
    }
    Ok(files)
}

/// Installed packages are untracked, so a fresh worktree has none and external calls would not resolve.
/// Link the working tree's node_modules (repo top and each project root) into the worktree where the commit has none.
/// Constraint: the commit is analyzed against the currently installed typings, not the ones it locked.
fn link_dependencies(ws: &Workspace, repo: &Repo, worktree: &str) {
    let mut dirs: Vec<String> = vec![repo.top.clone()];
    for p in &ws.projects {
        if !dirs.contains(&p.root) {
            dirs.push(p.root.clone());
        }
    }
    for dir in dirs {
        let rel = npath::relative(&repo.top, &dir);
        if rel.starts_with("..") {
            continue;
        }
        let from = npath::join(&[&dir, "node_modules"]);
        let to = npath::join(&[worktree, &rel, "node_modules"]);
        if Path::new(&from).exists()
            && !Path::new(&to).exists()
            && Path::new(&to).parent().is_some_and(|p| p.exists())
        {
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(&from, &to);
        }
    }
}

/// Cache key of a commit or of the staged tree (the index listing names every staged blob).
fn revision_key(repo: &Repo, rev: &Revision) -> Result<String, GitError> {
    match rev {
        Revision::Commit(sha) => Ok(sha.clone()),
        _ => Ok(format!(
            "staged-{}",
            sha256(&git(&repo.top, &["ls-files", "--stage", "-z"])?)
        )),
    }
}

/// Index and rule findings of the workspace at a commit or at the staged tree, cached at
/// <root>/.skim/<name>-<key>.db. A cache miss writes the revision into a temporary directory that is always removed
/// afterwards (`git worktree add --detach` for a commit, `git checkout-index` for the staged tree; neither changes
/// refs, the index or the working tree), loads the workspace and its .skim-rules.yaml from there, indexes it, runs
/// the rules while the sources exist, and builds the cache under a temporary name before renaming it into place.
pub fn index_revision(
    ws: &Workspace,
    repo: &Repo,
    rev: &Revision,
    name: &str,
) -> Result<Store, String> {
    assert!(
        *rev != Revision::Worktree,
        "a worktree revision is the live index"
    );
    let dir = npath::join(&[&ws.root, SKIM_DIR]);
    let key = revision_key(repo, rev).map_err(|e| e.to_string())?;
    let path = npath::join(&[&dir, &format!("{name}-{key}.db")]);
    if Path::new(&path).exists() {
        return open_database(&path).map_err(|e| e.to_string());
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let outside: Vec<&str> = ws
        .projects
        .iter()
        .filter(|p| npath::relative(&repo.top, &p.root).starts_with(".."))
        .map(|p| p.name.as_str())
        .collect();
    if !outside.is_empty() {
        return Err(GitError::Failed(format!(
            "blast needs every workspace project inside the repository at {}; outside: {}",
            repo.top,
            outside.join(", ")
        ))
        .to_string());
    }
    let worktree = std::env::temp_dir().join(format!(
        "skim-worktree-{}-{}",
        std::process::id(),
        &sha256(&path)[..8]
    ));
    let worktree_s = worktree.to_string_lossy().into_owned();
    let partial = format!("{path}.{}.partial", std::process::id());
    let built = (|| -> Result<(), String> {
        std::fs::create_dir_all(&worktree).map_err(|e| e.to_string())?;
        match rev {
            Revision::Commit(sha) => {
                git(
                    &repo.top,
                    &["worktree", "add", "--detach", "--quiet", &worktree_s, sha],
                )
                .map_err(|e| e.to_string())?;
            }
            _ => {
                git(
                    &repo.top,
                    &[
                        "checkout-index",
                        "--all",
                        "--force",
                        &format!("--prefix={worktree_s}/"),
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        link_dependencies(ws, repo, &worktree_s);
        let store = open_database(&partial).map_err(|e| e.to_string())?;
        let at = load_workspace(&npath::join(&[
            &worktree_s,
            &npath::relative(&repo.top, &ws.root),
        ]))?;
        crate::index::index_workspace(&at, &store, &crate::index::frontend::Native)?;
        // the OSV cache of the live workspace: a revision's lockfile is matched against the same records
        let graph = CallGraph::new(&store);
        crate::rules::check::run_checks(&at, &store, &ws.root, &graph)?;
        drop(graph);
        store
            .db
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
            .map_err(|e| e.to_string())?;
        drop(store);
        std::fs::rename(&partial, &path).map_err(|e| e.to_string())
    })();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{partial}{suffix}"));
    }
    if matches!(rev, Revision::Commit(_)) {
        let _ = try_git(&repo.top, &["worktree", "remove", "--force", &worktree_s]);
    }
    let _ = std::fs::remove_dir_all(&worktree);
    if matches!(rev, Revision::Commit(_)) {
        let _ = try_git(&repo.top, &["worktree", "prune"]);
    }
    built?;
    open_database(&path).map_err(|e| e.to_string())
}
