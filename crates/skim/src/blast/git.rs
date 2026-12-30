//! Git revisions of the workspace: diffs as logical line ranges, and cached indexes of past revisions
//! (src/blast/git.ts).

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::cite::lines_of;
use crate::git::{GitError, Hardened, Repo, git, git_with, try_git};
use crate::npath;
use crate::slice::graph::CallGraph;
use crate::store::{SKIM_DIR, Store, open_database, open_readonly};
use crate::workspace::{Concealing, Workspace, load_workspace};
use skim_core::js;
use skim_core::model::sha256;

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

    /// The repo-relative path of a logical path, when a project inside the repo owns it.
    pub fn to_repo(&self, logical: &str) -> Option<String> {
        self.projects
            .iter()
            .find(|(prefix, _)| prefix.is_empty() || logical.starts_with(prefix.as_str()))
            .map(|(prefix, dir)| {
                let rest = &logical[prefix.len()..];
                if dir.is_empty() {
                    rest.to_string()
                } else {
                    format!("{dir}/{rest}")
                }
            })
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
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )?
    .ok_or_else(|| GitError::Failed(format!("unknown git revision \"{rev}\"")))
}

/// Untracked, not ignored files of the workspace projects inside the repo, as sorted logical paths; never those of a
/// .skim directory, which skim writes itself and git may not ignore.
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
        .filter(|f| !f.is_empty() && !f.split('/').any(|s| s == SKIM_DIR))
        .filter_map(|f| paths.to_logical(f))
        .collect();
    js::sort_strings(&mut out);
    Ok(out)
}

/// The text of a file as fsx::read_utf8 reads it; None when it cannot be read or is binary. Git takes a file with a NUL
/// near its start for binary, so of such a file only the start is read.
fn text_of(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take(8000).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    file.read_to_end(&mut bytes).ok()?;
    Some(
        String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
    )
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
    /// Text of the deleted and of the added lines with their line numbers (at most MAX_DIFF_LINES each); none for a
    /// symbolic link, whose content is a path.
    pub removed: Vec<(i64, String)>,
    pub added: Vec<(i64, String)>,
    /// How many lines the diff adds and removes; not limited.
    pub lines_added: usize,
    pub lines_removed: usize,
}

/// Lines of text a file diff keeps on each side.
pub const MAX_DIFF_LINES: usize = 20_000;

/// Prefixes pinned on every diff, so the header does not depend on diff.noprefix or diff.mnemonicPrefix.
const SRC_PREFIX: &str = "a/";
const DST_PREFIX: &str = "b/";

/// The repo-relative path of a `diff --git` header. Without renames both sides name the same path, so an
/// unquoted header splits at its midpoint (spaces, quotes and header-like text stay intact); git quotes in C style
/// a path holding control characters, quotes or backslashes.
fn header_path(rest: &str) -> Option<String> {
    if let Some(quoted) = rest.strip_prefix('"') {
        let (bytes, end) = unquote_c(quoted)?;
        let old = String::from_utf8_lossy(&bytes).into_owned();
        let old = old.strip_prefix(SRC_PREFIX)?;
        let (new_bytes, _) = unquote_c(quoted[end..].strip_prefix(" \"")?)?;
        let new = String::from_utf8_lossy(&new_bytes).into_owned();
        return (new.strip_prefix(DST_PREFIX) == Some(old)).then(|| old.to_string());
    }
    let rest = rest.strip_prefix(SRC_PREFIX)?;
    let sep = format!(" {DST_PREFIX}");
    let len = rest.len().checked_sub(sep.len())?;
    if len % 2 != 0 {
        return None;
    }
    let half = len / 2;
    let (old, mid, new) = (
        rest.get(..half)?,
        rest.get(half..half + sep.len())?,
        rest.get(half + sep.len()..)?,
    );
    (mid == sep && old == new).then(|| old.to_string())
}

/// Decodes a C-quoted string whose opening quote is consumed: its bytes and the index after the closing quote.
fn unquote_c(s: &str) -> Option<(Vec<u8>, usize)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                i += 1;
                let c = *b.get(i)?;
                match c {
                    b'0'..=b'3' => {
                        out.push(u8::from_str_radix(s.get(i..i + 3)?, 8).ok()?);
                        i += 2;
                    }
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'v' => out.push(11),
                    b'"' | b'\\' => out.push(c),
                    _ => return None,
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    None
}

/// Parses `git diff -U0 --no-renames` output made with the pinned prefixes into per-file changed ranges and lines, with
/// paths mapped to logical paths. A path comes from the `diff --git` header and the new/deleted file markers, never
/// from `---`/`+++` lines, which hunk content can imitate: inside a hunk every line is content. A file without hunks
/// (mode-only, binary or empty) is kept with empty ranges: its path changed but no line range is known, so none is
/// invented.
pub fn parse_diff(text: &str, to_logical: &dyn Fn(&str) -> Option<String>) -> Vec<FileDiff> {
    struct Block {
        path: Option<String>,
        added: bool,
        deleted: bool,
        link: bool,
        /// The next old and new line numbers inside a hunk; None before the first hunk.
        at: Option<(i64, i64)>,
        diff: FileDiff,
    }
    let mut blocks: Vec<Block> = Vec::new();
    for raw in text.split('\n') {
        if let Some(rest) = raw.strip_prefix("diff --git ") {
            blocks.push(Block {
                path: header_path(rest),
                added: false,
                deleted: false,
                link: false,
                at: None,
                diff: FileDiff::default(),
            });
        } else if let Some(cur) = blocks.last_mut() {
            if let (Some((old, new)), Some(first)) = (cur.at, raw.bytes().next())
                && matches!(first, b'+' | b'-' | b' ' | b'\\')
            {
                let keep = |v: &mut Vec<(i64, String)>, n: i64| {
                    if v.len() < MAX_DIFF_LINES {
                        v.push((n, raw[1..].to_string()));
                    }
                };
                match first {
                    b'+' => {
                        cur.diff.lines_added += 1;
                        if !cur.link {
                            keep(&mut cur.diff.added, new);
                        }
                        cur.at = Some((old, new + 1));
                    }
                    b'-' => {
                        cur.diff.lines_removed += 1;
                        if !cur.link {
                            keep(&mut cur.diff.removed, old);
                        }
                        cur.at = Some((old + 1, new));
                    }
                    b' ' => cur.at = Some((old + 1, new + 1)),
                    _ => {}
                }
            } else if cur.at.is_none() && raw.starts_with("new file mode ") {
                cur.added = true;
                cur.link = raw.ends_with(" 120000");
            } else if cur.at.is_none() && raw.starts_with("deleted file mode ") {
                cur.deleted = true;
                cur.link = raw.ends_with(" 120000");
            } else if cur.at.is_none()
                && (raw.starts_with("index ") || raw.starts_with("new mode "))
                && raw.ends_with(" 120000")
            {
                cur.link = true;
            } else if let Some(m) =
                skim_core::re!(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").exec(raw)
            {
                let n = |i: usize| js::parse_float(&m.get(i).unwrap_or_default()) as i64;
                let (old_start, old_count) = (n(1), if m.get(2).is_none() { 1 } else { n(2) });
                let (new_start, new_count) = (n(3), if m.get(4).is_none() { 1 } else { n(4) });
                cur.at = Some((old_start.max(1), new_start.max(1)));
                if old_count > 0 {
                    cur.diff.old_ranges.push(LineRange {
                        start: old_start,
                        end: old_start + old_count - 1,
                    });
                }
                // a pure deletion touches the line after which it happened
                cur.diff.new_ranges.push(if new_count > 0 {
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
    blocks
        .into_iter()
        .filter_map(|b| {
            let logical = to_logical(&b.path?)?;
            let mut d = b.diff;
            d.old_path = (!b.added).then(|| logical.clone());
            d.new_path = (!b.deleted).then_some(logical);
            Some(d)
        })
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

/// The plumbing diff of base against head: diff-tree between commits, diff-index against the git index or the working
/// tree. Unlike porcelain git diff, neither refreshes or writes the repository's index.
fn diff_command<'a>(base: &'a str, head: &'a Revision) -> Vec<&'a str> {
    match head {
        Revision::Commit(sha) => vec!["diff-tree", "-r", base, sha],
        Revision::Staged => vec!["diff-index", "--cached", base],
        Revision::Worktree => vec!["diff-index", base],
    }
}

/// Diff between base and head, limited to the workspace projects inside the repo.
pub fn diff(
    repo: &Repo,
    paths: &PathMap,
    base: &str,
    head: &Revision,
) -> Result<Vec<FileDiff>, GitError> {
    let mut args = vec!["-c", "core.quotepath=off"];
    let command = diff_command(base, head);
    args.push(command[0]);
    args.extend([
        "-p",
        "-U0",
        "--no-renames",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ]);
    args.extend(&command[1..]);
    args.extend(paths.scope());
    let text = git(&repo.top, &args)?;
    let mut files = parse_diff(&text, &|p| paths.to_logical(p));
    if *head != Revision::Worktree {
        return Ok(files);
    }
    // the working tree diff omits untracked files: treat them as added, every line of a regular text file added
    for rel in untracked_files(repo, paths)? {
        let text = paths
            .to_repo(&rel)
            .map(|r| npath::join(&[&repo.top, &r]))
            .filter(|abs| std::fs::symlink_metadata(abs).is_ok_and(|m| m.is_file()))
            .and_then(|abs| text_of(Path::new(&abs)))
            .unwrap_or_default();
        let added = text
            .lines()
            .take(MAX_DIFF_LINES)
            .enumerate()
            .map(|(i, l)| (i as i64 + 1, l.to_string()))
            .collect();
        files.push(FileDiff {
            old_path: None,
            new_path: Some(rel),
            old_ranges: vec![],
            new_ranges: vec![LineRange {
                start: 1,
                end: MAX_LINE,
            }],
            removed: vec![],
            added,
            lines_added: text.lines().count(),
            lines_removed: 0,
        });
    }
    Ok(files)
}

/// Time and output one read of a revision's file may take.
const TEXT_TIME: std::time::Duration = std::time::Duration::from_secs(60);
const TEXT_BYTES: usize = 4 << 20;

/// The lines of a file in a revision, by its logical path; None when they cannot be read. git is set up by the first
/// read that needs it and serves the next ones.
pub fn revision_lines(
    git: &std::cell::OnceCell<Option<Hardened>>,
    repo: &Repo,
    paths: &PathMap,
    rev: &Revision,
    file: &str,
) -> Option<Vec<String>> {
    let path = paths.to_repo(file)?;
    let object = match rev {
        Revision::Commit(sha) => format!("{sha}:{path}"),
        Revision::Staged => format!(":{path}"),
        Revision::Worktree => {
            let abs = npath::join(&[&repo.top, &path]);
            let regular = std::fs::symlink_metadata(&abs).is_ok_and(|m| m.is_file());
            let text = crate::fsx::read_utf8(Path::new(&abs)).ok();
            return text.filter(|_| regular).map(|t| lines_of(file, &t));
        }
    };
    let run = git
        .get_or_init(|| Hardened::new(&repo.top).ok())
        .as_ref()?
        .bounded(&["cat-file", "blob", &object], TEXT_TIME, TEXT_BYTES)
        .ok()?;
    (run.code == Some(0)).then(|| lines_of(file, &run.stdout))
}

/// The texts of a revision's files. The first read of a commit or of the index fetches those of files at once; a text is
/// given away when it is asked for, so that none stays longer than it is needed.
pub struct Texts<'a> {
    repo: &'a Repo,
    paths: &'a PathMap,
    rev: &'a Revision,
    files: Vec<&'a str>,
    /// Set up once for all revisions.
    git: &'a std::cell::OnceCell<Option<Hardened>>,
    known: std::cell::RefCell<std::collections::HashMap<String, Option<String>>>,
    fetched: std::cell::Cell<bool>,
}

/// None when it cannot be read.
pub type Text = Option<std::rc::Rc<Vec<String>>>;

impl<'a> Texts<'a> {
    pub fn new(
        repo: &'a Repo,
        paths: &'a PathMap,
        rev: &'a Revision,
        files: Vec<&'a str>,
        git: &'a std::cell::OnceCell<Option<Hardened>>,
    ) -> Texts<'a> {
        Texts {
            repo,
            paths,
            rev,
            files,
            git,
            known: Default::default(),
            fetched: Default::default(),
        }
    }

    pub fn lines(&self, file: &str) -> Text {
        if !self.fetched.replace(true) {
            self.fetch(&self.files);
        }
        match self.known.borrow_mut().remove(file) {
            Some(text) => text.map(|t| lines_of(file, &t).into()),
            None => revision_lines(self.git, self.repo, self.paths, self.rev, file).map(Into::into),
        }
    }

    /// The text of a file, which stays for the one who asks for its lines.
    pub fn peek(&self, file: &str) -> Option<String> {
        if !self.fetched.replace(true) {
            self.fetch(&self.files);
        }
        if let Some(text) = self.known.borrow().get(file) {
            return text.clone();
        }
        revision_lines(self.git, self.repo, self.paths, self.rev, file).map(|l| l.join("\n"))
    }

    /// Reads the texts of files at once; the working tree is read file by file.
    pub fn fetch(&self, files: &[&str]) {
        let rev = match self.rev {
            Revision::Commit(sha) => sha.as_str(),
            Revision::Staged => "",
            Revision::Worktree => return,
        };
        // a question ends with its line: a path holding a line end is read alone
        let (files, objects): (Vec<&str>, Vec<String>) = files
            .iter()
            .filter_map(|f| Some((*f, format!("{rev}:{}", self.paths.to_repo(f)?))))
            .filter(|(_, o)| !o.contains('\n'))
            .unzip();
        if files.is_empty() {
            return;
        }
        let git = self.git.get_or_init(|| Hardened::new(&self.repo.top).ok());
        let Some(git) = git else {
            return;
        };
        let texts = blobs(git, &objects, TEXT_BYTES);
        self.known
            .borrow_mut()
            .extend(files.into_iter().map(str::to_string).zip(texts));
    }
}

/// The texts of objects in their order; None for one that is missing, no file, larger than most bytes, or not read
/// within the limits. The sizes are asked first, so what is too large is never sent, and each answer is known by its id.
fn blobs(git: &Hardened, objects: &[String], most: usize) -> Vec<Option<String>> {
    let mut out = vec![None; objects.len()];
    fn lines<'o>(v: impl Iterator<Item = &'o str>) -> Vec<u8> {
        v.flat_map(|o| [o, "\n"]).collect::<String>().into_bytes()
    }
    // "blob 12 <id>", or the question and why it has no answer
    let room = objects.iter().map(|o| o.len() + 200).sum();
    let Ok(sizes) = git.bounded_input(
        &[
            "cat-file",
            "--batch-check=%(objecttype) %(objectsize) %(objectname)",
        ],
        lines(objects.iter().map(String::as_str)),
        TEXT_TIME,
        room,
    ) else {
        return out;
    };
    let whole = sizes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let sizes = String::from_utf8_lossy(&sizes[..whole]).into_owned();
    let mut found: Vec<(usize, usize, &str)> = Vec::new();
    for (i, line) in sizes.split_terminator('\n').enumerate().take(out.len()) {
        if let Some((size, id)) = line.strip_prefix("blob ").and_then(|l| l.split_once(' '))
            && let Ok(size) = size.parse::<usize>()
            && size <= most
        {
            found.push((i, size, id));
        }
    }
    if found.is_empty() {
        return out;
    }
    let room = found.iter().map(|(_, size, id)| size + id.len() + 40).sum();
    let Ok(texts) = git.bounded_input(
        &["cat-file", "--batch"],
        lines(found.iter().map(|f| f.2)),
        TEXT_TIME,
        room,
    ) else {
        return out;
    };
    for (i, text) in answers(&texts, &found) {
        out[i] = Some(text);
    }
    out
}

/// The texts "cat-file --batch" gave, by position. found: position, size and id of each object asked for, in order.
fn answers(texts: &[u8], found: &[(usize, usize, &str)]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut rest = texts;
    for (i, size, id) in found.iter().copied() {
        if let Some(text) = rest.strip_prefix(format!("{id} blob {size}\n").as_bytes()) {
            if text.get(size) != Some(&b'\n') {
                break;
            }
            out.push((i, String::from_utf8_lossy(&text[..size]).into_owned()));
            rest = &text[size + 1..];
        } else if let Some(next) = rest.strip_prefix(format!("{id} missing\n").as_bytes()) {
            rest = next;
        } else {
            break;
        }
    }
    out
}

/// Files renamed or copied between base and head inside the workspace projects, as (old, new) logical paths, by git's
/// similarity detection (50%). The working tree's untracked files are not compared.
pub fn renames(
    repo: &Repo,
    paths: &PathMap,
    base: &str,
    head: &Revision,
) -> Result<Vec<(String, String)>, GitError> {
    let mut args = vec!["-c", "core.quotepath=off"];
    let command = diff_command(base, head);
    args.push(command[0]);
    args.extend([
        "-M",
        "--name-status",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
    ]);
    args.extend(&command[1..]);
    args.extend(paths.scope());
    let text = git(&repo.top, &args)?;
    let mut out = Vec::new();
    let mut fields = text.split('\0');
    while let Some(status) = fields.next() {
        if status.is_empty() {
            continue;
        }
        let first = fields.next().unwrap_or_default();
        if status.starts_with('R') {
            let second = fields.next().unwrap_or_default();
            if let (Some(a), Some(b)) = (paths.to_logical(first), paths.to_logical(second)) {
                out.push((a, b));
            }
        } else if status.starts_with('C') {
            fields.next();
        }
    }
    Ok(out)
}

/// Commits reachable from head (HEAD for the staged and working tree heads) but not from base, newest first: at most
/// max as (sha, subject), and how many there are.
pub fn commits(
    repo: &Repo,
    base: &str,
    head: &Revision,
    max: usize,
) -> Result<(Vec<(String, String)>, usize), GitError> {
    let tip = match head {
        Revision::Commit(sha) => sha.as_str(),
        _ => "HEAD",
    };
    let range = format!("{base}..{tip}");
    let total = git(
        &repo.top,
        &["rev-list", "--count", "--end-of-options", &range],
    )?;
    let count = format!("-n{max}");
    let log = git(
        &repo.top,
        &[
            "log",
            &count,
            "--format=%H%x00%s%x00",
            "--end-of-options",
            &range,
        ],
    )?;
    let mut out = Vec::new();
    let mut fields = log.split('\0');
    while let (Some(sha), Some(subject)) = (fields.next(), fields.next()) {
        let sha = js::trim(sha);
        if !sha.is_empty() {
            out.push((sha.to_string(), subject.to_string()));
        }
    }
    let total = js::trim(&total).parse().unwrap_or(out.len());
    Ok((out, total))
}

/// Installed packages are untracked, so a materialized revision has none and external calls would not resolve.
/// The directories of the working tree whose node_modules are linked into the revision where the commit has none
/// (repo top and each project root), as (directory, path relative to the repo top).
/// Constraint: the commit is analyzed against the currently installed typings, not the ones it locked; the cache of
/// the revision is keyed on the state of those directories (see inputs_key), so an install invalidates it.
fn dependency_dirs(ws: &Workspace, repo: &Repo) -> Vec<(String, String)> {
    let mut dirs: Vec<String> = vec![repo.top.clone()];
    for p in &ws.projects {
        if !dirs.contains(&p.root) {
            dirs.push(p.root.clone());
        }
    }
    dirs.into_iter()
        .map(|d| {
            let rel = npath::relative(&repo.top, &d);
            (d, rel)
        })
        .filter(|(_, rel)| !rel.starts_with(".."))
        .collect()
}

fn link_dependencies(ws: &Workspace, repo: &Repo, tree: &str) {
    for (dir, rel) in dependency_dirs(ws, repo) {
        let from = npath::join(&[&dir, "node_modules"]);
        let to = npath::join(&[tree, &rel, "node_modules"]);
        if Path::new(&from).exists()
            && !Path::new(&to).exists()
            && Path::new(&to).parent().is_some_and(|p| p.exists())
        {
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(&from, &to);
        }
    }
}

/// The most revision indexes kept in .skim, and the most bytes they take together; the least recently used go first.
const MAX_REVISIONS: usize = 24;
const MAX_REVISION_BYTES: u64 = 512 << 20;
/// A partial file without a lock (see hold) that is older than this belongs to a process that died.
const STALE_PARTIAL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// What a revision is made of: the commit, or the exact staged listing (mode, blob and path of every entry), read
/// once so the key and the files materialized under it cannot differ.
struct Snapshot {
    key: String,
    /// The staged tree as ls-files --stage -z lists it; empty for a commit.
    listing: String,
}

fn snapshot(repo: &Repo, rev: &Revision) -> Result<Snapshot, GitError> {
    match rev {
        Revision::Commit(sha) => Ok(Snapshot {
            key: sha.clone(),
            listing: String::new(),
        }),
        _ => {
            let listing = git(&repo.top, &["ls-files", "--stage", "-z"])?;
            Ok(Snapshot {
                key: format!("staged-{}", sha256(&listing)),
                listing,
            })
        }
    }
}

/// Writes the snapshot's files into scratch/tree through a private index file: no ref, the repository's index, its
/// working tree and its worktree list are touched, and nothing is left behind to prune.
fn materialize(repo: &Repo, rev: &Revision, snap: &Snapshot, scratch: &Path) -> Result<(), String> {
    let index = scratch.join("index").to_string_lossy().into_owned();
    let tree = scratch.join("tree");
    std::fs::create_dir(&tree).map_err(|e| e.to_string())?;
    let env = [("GIT_INDEX_FILE", index.as_str())];
    match rev {
        Revision::Commit(sha) => {
            git_with(&repo.top, &["read-tree", sha], &env, &[]).map_err(|e| e.to_string())?;
        }
        _ => {
            git_with(
                &repo.top,
                &["update-index", "-z", "--index-info"],
                &env,
                snap.listing.as_bytes(),
            )
            .map_err(|e| e.to_string())?;
        }
    }
    let prefix = format!("--prefix={}/", tree.to_string_lossy());
    git_with(
        &repo.top,
        &["checkout-index", "--all", "--force", &prefix],
        &env,
        &[],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Digest of what an index of any revision depends on besides the revision: the analyzer (this skim: its version, the
/// schema and extractor it writes, the language versions it folds into hashes, and the binary itself) and the
/// installed packages linked into the revision.
fn inputs_key(ws: &Workspace, repo: &Repo) -> String {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(&p).ok().map(|m| (p, m)))
        .map(|(p, m)| format!("{}:{}:{}", p.display(), m.len(), crate::fsx::mtime_ms(&m)))
        .unwrap_or_default();
    let deps: Vec<String> = dependency_dirs(ws, repo)
        .iter()
        .map(|(dir, rel)| {
            let state = std::fs::symlink_metadata(npath::join(&[dir, "node_modules"]))
                .map(|m| format!("{}:{}", m.len(), crate::fsx::mtime_ms(&m)))
                .unwrap_or_default();
            format!("{rel}={state}")
        })
        .collect();
    sha256(&format!(
        "{}|{}|{}|{}|{}|{}|{exe}|{}",
        env!("CARGO_PKG_VERSION"),
        crate::scan::conceal::policy(ws),
        crate::store::SCHEMA_VERSION,
        crate::index::EXTRACTOR_VERSION,
        crate::index::TS_VERSION,
        crate::index::GRAMMAR_VERSION,
        deps.join(",")
    ))
}

/// Digest of the OSV cache of the live workspace, which vulnerability findings are matched against: every file's
/// relative path, size and modification time.
fn osv_key(root: &str) -> String {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(m) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            if m.is_dir() {
                walk(&e.path(), base, out);
            } else if m.is_file() {
                let rel = e
                    .path()
                    .strip_prefix(base)
                    .unwrap_or(&e.path())
                    .to_string_lossy()
                    .into_owned();
                out.push(format!("{rel}:{}:{}", m.len(), crate::fsx::mtime_ms(&m)));
            }
        }
    }
    let base = Path::new(root).join(SKIM_DIR).join("osv");
    let mut entries = Vec::new();
    walk(&base, &base, &mut entries);
    entries.sort();
    sha256(&entries.join("\n"))
}

/// A published revision index that answers the request: made by this analyzer from these inputs and, when findings
/// are asked for, with every rule run against this OSV cache.
fn valid_cache(path: &str, inputs: &str, osv: Option<&str>) -> Option<Store> {
    let store = open_readonly(path).ok()??;
    if store.meta("inputs").ok()?.as_deref() != Some(inputs) {
        return None;
    }
    if let Some(osv) = osv
        && (store.meta("findings").ok()?.as_deref() != Some("complete")
            || store.meta("osv").ok()?.as_deref() != Some(osv))
    {
        return None;
    }
    Some(store)
}

/// base-<key>.db or head-<key>.db, the key of a snapshot being a commit or the digest of the staged files.
fn is_revision_file(name: &str) -> bool {
    skim_core::re!(r"^(base|head)-([0-9a-f]{40}|[0-9a-f]{64}|staged-[0-9a-f]{64})\.db$").test(name)
}

/// Removes the cached revision indexes at root that opened as skim's own and are damaged inside; one that does not
/// open is built again and replaced where it is asked for (valid_cache). True when one was removed.
pub fn remove_damaged_revisions(root: &str) -> bool {
    let dir = Path::new(root).join(SKIM_DIR);
    let mut removed = false;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        if is_revision_file(&e.file_name().to_string_lossy())
            && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && let Ok(Some(store)) = open_readonly(&path.to_string_lossy())
            && store.is_damaged().unwrap_or(false)
        {
            removed |= std::fs::remove_file(&path).is_ok();
        }
    }
    removed
}

/// The process that builds a partial file, by its name (see index_revision and fsx::unique_suffix).
fn builder_of(name: &str) -> Option<i32> {
    let (file, rest) = name.split_once(".db.")?;
    let (suffix, _) = rest.split_once(".partial")?;
    if !is_revision_file(&format!("{file}.db")) {
        return None;
    }
    suffix.split_once('-')?.0.parse().ok()
}

/// Locks what was just made at new and gives it its name at path, by which others look for it: under that name it is
/// locked for as long as its build runs. The system frees the lock when the process ends, however it ends. None when it
/// cannot be locked; it then keeps the name new.
fn hold(new: &Path, path: &Path) -> Option<File> {
    let file = File::open(new).ok()?;
    file.try_lock().ok()?;
    std::fs::rename(new, path).ok()?;
    Some(file)
}

/// The lock of what a dead build left at path (see hold); None when its build runs or that cannot be told. Whoever has
/// the lock may remove it, the locked file or directory last, so that a removal that is cut short can be finished.
fn abandoned(path: &Path) -> Option<File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    // another process may have removed it before the lock was free, and the name may be in use again
    let (held, named) = (file.metadata().ok()?, std::fs::symlink_metadata(path).ok()?);
    ((held.dev(), held.ino()) == (named.dev(), named.ino())).then_some(file)
}

/// Removes the source copies in temp that dead builds of this user left, of any project. One that a skim without locks
/// made has another name and stays, as nothing tells whether it is in use.
fn remove_dead_copies(temp: &Path) {
    // SAFETY: geteuid has no preconditions and cannot fail
    let user = unsafe { libc::geteuid() };
    for e in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        if skim_core::re!(r"^skim-source-[0-9a-f]{8}-[0-9]+-[0-9]+-[0-9]+$")
            .test(&e.file_name().to_string_lossy())
            && std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir() && m.uid() == user)
            && let Some(_lock) = abandoned(&e.path())
        {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The lock file of the build a partial file, or a file SQLite keeps beside it, belongs to.
fn lock_of(partial: &Path) -> Option<PathBuf> {
    let name = partial.file_name()?.to_str()?;
    let (stem, _) = name.split_once(".partial")?;
    Some(partial.with_file_name(format!("{stem}.partial-lock")))
}

/// Removes a partial file, what SQLite keeps beside it and, last, its lock file.
fn remove_partial(partial: &str) {
    for suffix in ["", "-wal", "-shm", "-journal", "-lock"] {
        let _ = std::fs::remove_file(format!("{partial}{suffix}"));
    }
}

/// Removes the partial files in dir whose build is dead by its lock.
fn remove_dead_partials(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path().to_string_lossy().into_owned();
        if builder_of(&e.file_name().to_string_lossy()).is_some()
            && let Some(partial) = path.strip_suffix("-lock")
            && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && let Some(_lock) = abandoned(Path::new(&path))
        {
            remove_partial(partial);
        }
    }
}

fn runs(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// Removes the revision indexes in dir that were made for other secrets than digest stands for, and what a dead process
/// left of one it built; only regular files of the names index_revision gives. False when one may be left: another
/// process still builds one, for which it may have asked the live index before the last change. A build without a lock
/// (see hold) counts as running while there is a process of its number. The unfinished ones are looked for first, as
/// one that is finished meanwhile gets its other name. A process that reads a removed file keeps its open handle; the
/// next request builds the index again.
pub fn remove_revisions(dir: &Path, digest: &str) -> bool {
    let files = || {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_file()))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
    };
    let removed = |path: &Path| {
        std::fs::remove_file(path).is_ok() || std::fs::symlink_metadata(path).is_err()
    };
    let mut all = true;
    remove_dead_partials(dir);
    for (name, path) in files() {
        if let Some(pid) = builder_of(&name) {
            let locked = lock_of(&path).is_some_and(|l| l.exists());
            all &= !locked && !runs(pid) && removed(&path);
        }
    }
    for (_, path) in files().filter(|(name, _)| is_revision_file(name)) {
        let made_for = open_readonly(&path.to_string_lossy())
            .ok()
            .flatten()
            .and_then(|s| s.meta("values").ok().flatten());
        if made_for.as_deref() != Some(digest) {
            all &= removed(&path);
        }
    }
    all
}

/// The values the live index conceals; none when there is no such index.
fn live_values(ws: &Workspace) -> Result<Vec<String>, String> {
    let path = npath::join(&[&ws.root, SKIM_DIR, "skim.db"]);
    match open_readonly(&path) {
        Ok(Some(live)) => Ok(crate::scan::conceal::Concealer::over(ws, &live)?.every_value()?),
        _ => Ok(Vec::new()),
    }
}

/// Marks a revision index as just used, so eviction drops the ones unused the longest.
fn touch(path: &str) {
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

/// Keeps the revision indexes in dir within the count and byte limits, least recently used first, never the file
/// named keep. Only regular files named base-*.db and head-*.db are considered (no link is followed, nothing else in
/// the directory is touched), and an old partial file without a lock is removed. Another process may be reading
/// an evicted file: it keeps its open handle, and a later request builds the index again. Best effort: a file that
/// cannot be removed stays.
fn evict_revisions(dir: &Path, keep: &Path, max_files: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    let mut files: Vec<(std::time::SystemTime, String, u64, std::path::PathBuf)> = Vec::new();
    for e in entries.flatten() {
        let Ok(m) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        let name = e.file_name().to_string_lossy().into_owned();
        let modified = m.modified().unwrap_or(now);
        if m.is_file() && builder_of(&name).is_some() {
            if now
                .duration_since(modified)
                .is_ok_and(|age| age > STALE_PARTIAL)
                && !lock_of(&e.path()).is_some_and(|l| l.exists())
            {
                let _ = std::fs::remove_file(e.path());
            }
        } else if m.is_file() && is_revision_file(&name) {
            files.push((modified, name, m.len(), e.path()));
        }
    }
    files.sort();
    let mut count = files.len();
    let mut bytes: u64 = files.iter().map(|f| f.2).sum();
    for (_, _, size, path) in files {
        if count <= max_files && bytes <= max_bytes {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            count -= 1;
            bytes -= size;
        }
    }
}

/// Index of the workspace at a commit or at the staged tree, cached at <root>/.skim/<name>-<key>.db with the inputs it
/// was made from. With findings, every rule has also run on the revision's own sources, so the findings are complete
/// and current against the OSV cache; without, no rule runs. A cached index serves a request only when its inputs
/// match now and, for findings, they are complete (an index-only one is built again with them, so review and CI never
/// read a partial result).
/// The rules take over what another index knows already (see taint_findings): beside, else the live one.
///
/// A miss materializes the revision into a private temporary directory (see materialize), loads the workspace and
/// its .skim-rules.yaml from there, indexes it, runs the rules while the sources exist, and builds the cache under a
/// name of its own before renaming it into place; concurrent builders of one key each publish a complete file, and
/// every failure removes what this call created and nothing else. What a build leaves that is killed, the next call
/// removes (see hold).
pub fn index_revision(
    ws: &Workspace,
    repo: &Repo,
    rev: &Revision,
    name: &str,
    with_findings: bool,
    beside: Option<&Store>,
) -> Result<Store, String> {
    assert!(
        *rev != Revision::Worktree,
        "a worktree revision is the live index"
    );
    let dir = npath::join(&[&ws.root, SKIM_DIR]);
    remove_dead_copies(&std::env::temp_dir());
    remove_dead_partials(Path::new(&dir));
    let snap = snapshot(repo, rev).map_err(|e| e.to_string())?;
    let path = npath::join(&[&dir, &format!("{name}-{}.db", snap.key)]);
    let inputs = inputs_key(ws, repo);
    let osv = with_findings.then(|| osv_key(&ws.root));
    let live = crate::scan::conceal::digest(ws, &live_values(ws)?);
    if let Some(store) = valid_cache(&path, &inputs, osv.as_deref())
        .filter(|s| matches!(s.meta("values"), Ok(Some(d)) if d == live))
    {
        touch(&path);
        evict_revisions(
            Path::new(&dir),
            Path::new(&path),
            MAX_REVISIONS,
            MAX_REVISION_BYTES,
        );
        return Ok(store);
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
    // with the time, as a later process can get the number of a dead one
    let suffix = format!(
        "{}-{}",
        crate::fsx::unique_suffix(),
        std::time::UNIX_EPOCH
            .elapsed()
            .map_or(0, |since| since.as_nanos())
    );
    let named = std::env::temp_dir().join(format!("skim-source-{}-{suffix}", &sha256(&path)[..8]));
    let unlocked = named.with_extension("new");
    // the sources may hold secrets and the temporary directory may be shared
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&unlocked)
        .map_err(|e| e.to_string())?;
    let copy_lock = hold(&unlocked, &named);
    let scratch = if copy_lock.is_some() { named } else { unlocked };
    let partial = format!("{path}.{suffix}.partial");
    let new_lock = format!("{partial}-lock.new");
    let partial_lock = File::create_new(&new_lock)
        .ok()
        .and_then(|_| hold(Path::new(&new_lock), Path::new(&format!("{partial}-lock"))));
    if partial_lock.is_none() {
        let _ = std::fs::remove_file(&new_lock);
    }
    let built = (|| -> Result<Store, String> {
        materialize(repo, rev, &snap, &scratch)?;
        let tree = scratch.join("tree").to_string_lossy().into_owned();
        link_dependencies(ws, repo, &tree);
        let store = open_database(&partial).map_err(|e| e.to_string())?;
        let mut at = load_workspace(&npath::join(&[
            &tree,
            &npath::relative(&repo.top, &ws.root),
        ]))?;
        // what the live workspace conceals, also where the revision says otherwise; asked once the partial file is
        // there, so that a run that changes it sees that this one may not know (see remove_revisions)
        let values = live_values(ws)?;
        let digest = crate::scan::conceal::digest(ws, &values);
        at.concealing = Some(Concealing {
            config: ws.config.clone(),
            values,
        });
        crate::index::index_workspace(&at, &store, &crate::index::frontend::Native)?;
        if with_findings {
            // the OSV cache of the live workspace: a revision's lockfile is matched against the same records
            let graph = CallGraph::new(&store);
            let live = match beside {
                Some(_) => None,
                None => open_readonly(&npath::join(&[&dir, "skim.db"])).unwrap_or(None),
            };
            let beside = beside.or(live.as_ref());
            crate::rules::check::run_checks(&at, &store, &ws.root, &graph, beside)?;
        }
        store
            .set_meta("values", &digest)
            .map_err(|e| e.to_string())?;
        store
            .set_meta("inputs", &inputs)
            .map_err(|e| e.to_string())?;
        store
            .set_meta("findings", if with_findings { "complete" } else { "none" })
            .map_err(|e| e.to_string())?;
        if let Some(osv) = &osv {
            store.set_meta("osv", osv).map_err(|e| e.to_string())?;
        }
        store
            .db
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
            .map_err(|e| e.to_string())?;
        drop(store);
        // opened before the rename: the handle stays valid whatever happens to the published name afterwards
        let reader = open_readonly(&partial)
            .map_err(|e| e.to_string())?
            .ok_or("the revision index vanished before it was published")?;
        std::fs::rename(&partial, &path).map_err(|e| e.to_string())?;
        Ok(reader)
    })();
    remove_partial(&partial);
    let _ = std::fs::remove_dir_all(&scratch);
    drop((copy_lock, partial_lock));
    let store = built?;
    evict_revisions(
        Path::new(&dir),
        Path::new(&path),
        MAX_REVISIONS,
        MAX_REVISION_BYTES,
    );
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;

    fn put(dir: &Path, name: &str, size: usize, age_s: u64) {
        let p = dir.join(name);
        std::fs::write(&p, vec![b'x'; size]).unwrap();
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age_s);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn eviction_drops_the_least_recently_used_by_count_and_bytes_and_only_revision_files() {
        let dir = TmpDir::new("evict");
        put(
            &dir,
            "base-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.db",
            10,
            400,
        );
        put(
            &dir,
            "base-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.db",
            10,
            300,
        );
        put(
            &dir,
            "head-cccccccccccccccccccccccccccccccccccccccc.db",
            10,
            200,
        );
        put(
            &dir,
            "base-dddddddddddddddddddddddddddddddddddddddd.db",
            10,
            100,
        );
        put(&dir, "skim.db", 1000, 900);
        put(&dir, "report.html", 1000, 900);
        put(
            &dir,
            "base-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.db.1-0.partial",
            10,
            10,
        );
        put(
            &dir,
            "base-eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.db.9-0.partial",
            10,
            3 * 24 * 3600,
        );
        std::os::unix::fs::symlink("/nonexistent-target", dir.join("base-link.db")).unwrap();

        evict_revisions(
            &dir,
            &dir.join("base-dddddddddddddddddddddddddddddddddddddddd.db"),
            3,
            u64::MAX,
        );
        assert_eq!(
            names(&dir),
            [
                "base-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.db.1-0.partial",
                "base-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.db",
                "base-dddddddddddddddddddddddddddddddddddddddd.db",
                "base-link.db",
                "head-cccccccccccccccccccccccccccccccccccccccc.db",
                "report.html",
                "skim.db"
            ],
            "count limit: oldest revision file and the dead build's partial go; the live partial, links and others stay"
        );

        evict_revisions(
            &dir,
            &dir.join("base-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.db"),
            usize::MAX,
            15,
        );
        assert_eq!(
            names(&dir),
            [
                "base-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.db.1-0.partial",
                "base-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.db",
                "base-link.db",
                "report.html",
                "skim.db"
            ],
            "byte limit: evicted oldest first (head-c, base-d); the kept file stays"
        );

        evict_revisions(
            &dir,
            &dir.join("base-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.db"),
            0,
            0,
        );
        assert!(
            dir.join("base-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.db")
                .exists(),
            "the file in use is never evicted"
        );
        assert!(dir.join("skim.db").exists() && dir.join("report.html").exists());
    }
}

#[cfg(test)]
mod text_tests {
    use super::*;
    use crate::tmpdir::TmpDir;

    fn repo(label: &str, files: &[(&str, &[u8])]) -> (TmpDir, Hardened) {
        let dir = TmpDir::canonical(label);
        let d = dir.to_string_lossy().into_owned();
        git(&d, &["init", "-q"]).unwrap();
        for (f, t) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
        git(&d, &["add", "-A"]).unwrap();
        let git = Hardened::new(&d).unwrap();
        (dir, git)
    }

    /// What has no text gets none, and every other object keeps its own.
    #[test]
    fn an_object_without_a_text_does_not_shift_the_others() {
        let (_dir, git) = repo(
            "git-texts-shift",
            &[
                ("a.ts", b"a\n"),
                ("dir/b c.ts", b"blob 2\nx missing\nno end"),
                ("empty.ts", b""),
                ("large.ts", &[b'l'; 101]),
                ("limit.ts", &[b'm'; 100]),
                ("nul.ts", b"n\0\nn\n"),
                ("same.ts", b"a\n"),
                ("z.ts", b"z\n"),
            ],
        );
        let ask: Vec<String> = [
            "a.ts",
            "none.ts",
            "dir/b c.ts",
            "large.ts",
            "empty.ts",
            "dir",
            "limit.ts",
            "nul.ts",
            "same.ts",
            "z.ts",
        ]
        .iter()
        .map(|f| format!(":{f}"))
        .collect();
        let limit = "m".repeat(100);
        assert_eq!(
            blobs(&git, &ask, 100)
                .iter()
                .map(Option::as_deref)
                .collect::<Vec<_>>(),
            [
                Some("a\n"),
                None,
                Some("blob 2\nx missing\nno end"),
                None,
                Some(""),
                None,
                Some(limit.as_str()),
                Some("n\0\nn\n"),
                Some("a\n"),
                Some("z\n"),
            ]
        );
        assert_eq!(blobs(&git, &ask[1..2], 100), [None]);
        assert_eq!(blobs(&git, &[], 100), Vec::<Option<String>>::new());
    }

    /// An object that went between the two questions has an answer of its own; what is cut or out of step ends the reading.
    #[test]
    fn each_answer_is_known_by_its_id() {
        let found = [(0, 2, "aa"), (3, 1, "bb"), (4, 2, "cc")];
        let of = |t: &str| {
            answers(t.as_bytes(), &found)
                .into_iter()
                .map(|(i, t)| format!("{i}{t}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of("aa blob 2\nxy\nbb blob 1\nz\ncc blob 2\n\n\n\n"),
            ["0xy", "3z", "4\n\n"]
        );
        assert_eq!(
            of("aa blob 2\nxy\nbb missing\ncc blob 2\nvw\n"),
            ["0xy", "4vw"]
        );
        assert_eq!(of("aa blob 2\nxy\ncc blob 2\nvw\n"), ["0xy"]);
        assert_eq!(of("aa blob 2\nxy\nbb blob 1\n"), ["0xy"]);
        assert_eq!(of("aa blob 2\nx"), Vec::<String>::new());
        // longer than it says
        assert_eq!(of("aa blob 2\nxyz\nbb blob 1\nz\n"), Vec::<String>::new());
    }

    /// The first read of a commit or the index fetches every file asked for; the working tree is read file by file.
    #[test]
    fn the_first_read_fetches_all_files() {
        let (dir, _) = repo("git-texts-all", &[("a.ts", b"a\n"), ("b.ts", b"b\nb\n")]);
        let at = Repo {
            top: dir.to_string_lossy().into_owned(),
        };
        let paths = PathMap {
            dirs: vec![String::new()],
            projects: vec![(String::new(), String::new())],
        };
        for (rev, known) in [(Revision::Staged, 2), (Revision::Worktree, 0)] {
            let git = Default::default();
            let texts = Texts::new(&at, &paths, &rev, vec!["a.ts", "none.ts", "b.ts"], &git);
            assert_eq!(texts.lines("a.ts").unwrap()[0], "a");
            assert_eq!(texts.known.borrow().len(), known, "{rev:?}");
            assert_eq!(texts.lines("none.ts"), None);
            assert_eq!(texts.lines("b.ts").unwrap()[..2], ["b", "b"]);
        }
    }

    /// An object that is named and cannot be read is unknown; those before and after it are not.
    #[test]
    fn an_object_that_is_gone_from_the_store_is_unknown() {
        let (dir, git) = repo(
            "git-texts-gone",
            &[("a.ts", b"a\n"), ("b.ts", b"b\n"), ("c.ts", b"c\n")],
        );
        let id = git.git(&["rev-parse", ":b.ts"]).unwrap();
        let id = id.trim();
        std::fs::remove_file(dir.join(".git/objects").join(&id[..2]).join(&id[2..])).unwrap();
        let ask = [":a.ts", ":b.ts", ":c.ts"].map(String::from);
        assert_eq!(
            blobs(&git, &ask, 100),
            [Some("a\n".to_string()), None, Some("c\n".to_string())]
        );
    }
}
