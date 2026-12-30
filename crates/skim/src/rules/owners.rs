//! Owners of workspace files (src/rules/owners.ts): CODEOWNERS first, else the author of most committed lines.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use crate::git::{GitError, Hardened, Repo, git, repo_of};
use crate::store::SKIM_DIR;
use crate::workspace::Workspace;
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::sha256_bytes;

/// The source of an owner that git blame could not find out, as the file's history could not be read.
const UNKNOWN: &str = "unknown";

#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    /// Empty when the owner is unknown.
    pub owners: Vec<String>,
    /// "codeowners", "blame" or UNKNOWN.
    pub source: &'static str,
    /// "CODEOWNERS:12", "7 of 9 committed lines" or why the owner is unknown.
    pub detail: String,
}

impl Owner {
    pub fn is_unknown(&self) -> bool {
        self.source == UNKNOWN
    }

    pub fn to_js(&self) -> Value {
        let mut o = Object::new();
        o.insert(
            "owners".into(),
            Value::Array(self.owners.iter().cloned().map(Value::String).collect()),
        );
        o.insert("source".into(), Value::str(self.source));
        o.insert("detail".into(), Value::str(self.detail.clone()));
        Value::Object(o)
    }

    fn from_js(v: &Value) -> Option<Owner> {
        let o = v.as_object()?;
        let owners = o
            .get("owners")?
            .as_array()?
            .iter()
            .map(|x| x.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        let source = match o.get("source")?.as_str()? {
            "codeowners" => "codeowners",
            "blame" => "blame",
            _ => return None,
        };
        Some(Owner {
            owners,
            source,
            detail: o.get("detail")?.as_str()?.to_string(),
        })
    }
}

struct CodeownersRule {
    test: JsRegex,
    owners: Vec<String>,
    line: usize,
}

/// GitHub's lookup order: the first CODEOWNERS file found is the only one used.
const CODEOWNERS_PATHS: &[&str] = &[".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

/// A CODEOWNERS pattern as a regex over repo-relative paths (gitignore-style): a leading or inner "/" anchors at the
/// repo top, otherwise it matches at any depth; "*" stays within a segment, "**" crosses segments; a match on a
/// directory covers everything under it, except "dir/*", which covers direct children only.
pub fn codeowners_pattern(pattern: &str) -> JsRegex {
    let chars: Vec<char> = pattern.chars().collect();
    let anchored =
        chars.first() == Some(&'/') || chars[..chars.len().saturating_sub(1)].contains(&'/');
    let mut p: &[char] = &chars;
    if p.first() == Some(&'/') {
        p = &p[1..];
    }
    if p.last() == Some(&'/') {
        p = &p[..p.len() - 1];
    }
    let mut body = String::new();
    let mut i = 0;
    while i < p.len() {
        let c = p[i];
        if c == '*' && p.get(i + 1) == Some(&'*') {
            let slash = p.get(i + 2) == Some(&'/');
            body.push_str(if slash { "(?:.*/)?" } else { ".*" });
            i += if slash { 2 } else { 1 };
        } else if c == '*' {
            body.push_str("[^/]*");
        } else if c == '?' {
            body.push_str("[^/]");
        } else {
            if ".+^${}()|[]\\".contains(c) {
                body.push('\\');
            }
            body.push(c);
        }
        i += 1;
    }
    let tail = if pattern.ends_with("/*") {
        ""
    } else {
        "(?:/.*)?"
    };
    JsRegex::new(
        &format!("^{}{body}{tail}$", if anchored { "" } else { "(?:.*/)?" }),
        "",
    )
    .expect("generated pattern is valid")
}

fn parse_codeowners(text: &str) -> Vec<CodeownersRule> {
    let mut out = Vec::new();
    for (i, raw) in skim_core::re!(r"\r?\n")
        .split(text)
        .into_iter()
        .map(Option::unwrap_or_default)
        .enumerate()
    {
        let l = js::trim(&skim_core::re!(r"(^|\s)#.*$").replace_first(&raw, "")).to_string();
        if l.is_empty() {
            continue;
        }
        let mut parts = skim_core::re!(r"\s+")
            .split(&l)
            .into_iter()
            .map(Option::unwrap_or_default);
        let pattern = parts.next().unwrap_or_default();
        out.push(CodeownersRule {
            test: codeowners_pattern(&pattern),
            owners: parts.collect(),
            line: i + 1,
        });
    }
    out
}

pub struct Owners<'w> {
    ws: &'w Workspace,
    repo: Option<Repo>,
    rules: Vec<CodeownersRule>,
    file: Option<&'static str>,
    memo: std::sync::Mutex<HashMap<String, Option<Owner>>>,
}

impl<'w> Owners<'w> {
    pub fn new(ws: &'w Workspace) -> Result<Self, String> {
        let repo = match repo_of(&ws.root) {
            Ok(r) => Some(r),
            Err(GitError::Failed(_)) => None,
            Err(e) => return Err(e.to_string()),
        };
        let top = repo.as_ref().map_or(ws.root.clone(), |r| r.top.clone());
        let file = CODEOWNERS_PATHS
            .iter()
            .copied()
            .find(|p| Path::new(&top).join(p).exists());
        let rules = match file {
            Some(f) => parse_codeowners(&crate::fsx::read_utf8(&Path::new(&top).join(f))?),
            None => Vec::new(),
        };
        Ok(Owners {
            ws,
            repo,
            rules,
            file,
            memo: Default::default(),
        })
    }

    /// True when the repository has a CODEOWNERS file.
    pub fn has_codeowners(&self) -> bool {
        self.file.is_some()
    }

    /// The CODEOWNERS owners of a file only (no blame fallback).
    pub fn declared(&self, file: &str) -> Result<Option<Owner>, String> {
        let abs = self.ws.abs_path(file)?;
        Ok(self
            .rule_of(&self.repo_path(&abs))
            .and_then(|r| self.owner_by(r)))
    }

    fn repo_path(&self, abs: &str) -> String {
        let top = self
            .repo
            .as_ref()
            .map_or(self.ws.root.as_str(), |r| r.top.as_str());
        crate::npath::relative(top, abs).replace('\\', "/")
    }

    /// The last CODEOWNERS rule that matches a file.
    fn rule_of(&self, repo_path: &str) -> Option<&CodeownersRule> {
        self.rules.iter().rev().find(|r| r.test.test(repo_path))
    }

    /// The owners a CODEOWNERS rule names; None for a rule without owners.
    fn owner_by(&self, rule: &CodeownersRule) -> Option<Owner> {
        (!rule.owners.is_empty()).then(|| Owner {
            owners: rule.owners.clone(),
            source: "codeowners",
            detail: format!("{}:{}", self.file.unwrap_or(""), rule.line),
        })
    }

    pub fn of(&self, file: &str) -> Result<Option<Owner>, String> {
        if let Some(hit) = self.memo.lock().unwrap().get(file) {
            return Ok(hit.clone());
        }
        self.find(&[file])?;
        Ok(self.memo.lock().unwrap().get(file).cloned().flatten())
    }

    /// Finds the owners of many files at once (each blame is a git process); of then answers from the memo. A file
    /// whose owner fails is left for of to report.
    pub fn prefetch(&self, files: &[&str]) {
        let _ = self.find(files);
    }

    /// Puts the owners of files into the memo, blaming those no rule matches and no stored answer covers; the first
    /// error.
    fn find(&self, files: &[&str]) -> Result<(), String> {
        let mut todo: Vec<&str> = files.to_vec();
        todo.sort_unstable();
        todo.dedup();
        let mut failed = None;
        let mut blamed: Vec<(&str, String, String)> = Vec::new();
        for file in todo {
            let abs = match self.ws.abs_path(file) {
                Ok(abs) => abs,
                Err(e) => {
                    failed.get_or_insert(e);
                    continue;
                }
            };
            let repo_path = self.repo_path(&abs);
            let owner = match self.rule_of(&repo_path) {
                Some(rule) => self.owner_by(rule),
                None if self.repo.is_some() => {
                    blamed.push((file, abs, repo_path));
                    continue;
                }
                None => None,
            };
            self.memo.lock().unwrap().insert(file.to_string(), owner);
        }
        let Some(repo) = self.repo.as_ref().filter(|_| !blamed.is_empty()) else {
            return failed.map_or(Ok(()), Err);
        };
        let paths: Vec<&str> = blamed.iter().map(|b| b.2.as_str()).collect();
        let history = History::read(repo, &paths);
        let head = history.as_ref().map_or("", |h| h.head.as_str());
        let keys = side_by_side(blamed.len(), |i| {
            history
                .as_ref()
                .and_then(|h| h.key(&blamed[i].1, &blamed[i].2))
        });
        let stored = history.as_ref().map(|_| self.stored()).unwrap_or_default();
        // the stored answer of a file whose key holds, of whatever commit
        let held = |i: usize| {
            stored
                .get(&blamed[i].2)
                .filter(|s| keys[i].as_ref() == Some(&s.key))
        };
        let moved = |i: usize| held(i).is_some_and(|s| s.head != head);
        let chain = history
            .as_ref()
            .filter(|_| (0..blamed.len()).any(moved))
            .and_then(|h| {
                let chain = Chain::read(repo, &h.head)?;
                // what gives commits other parents is in the digest, and the chain was read after it
                (History::read(repo, &paths)?.digest == h.digest).then_some(chain)
            });
        let answers = side_by_side(blamed.len(), |i| {
            let (_, abs, repo_path) = &blamed[i];
            let still = held(i).filter(|s| {
                s.head == head || chain.as_ref().is_some_and(|c| c.keeps(&s.head, repo_path))
            });
            match still {
                Some(s) => (Ok(Some(s.owner.clone())), false),
                None => (self.blame(repo, abs, repo_path), true),
            }
        });
        // read again: a commit or an edit made meanwhile may be in an answer of git blame and not in its key
        let now = answers
            .iter()
            .zip(&keys)
            .any(|((_, asked), key)| *asked && key.is_some())
            .then(|| History::read(repo, &paths))
            .flatten()
            .filter(|now| now.head == head);
        let mut fresh = Vec::new();
        for (i, (answer, asked)) in answers.into_iter().enumerate() {
            let (file, abs, repo_path) = &blamed[i];
            let owner = match answer {
                Ok(owner) => owner,
                Err(e) => {
                    failed.get_or_insert(e);
                    continue;
                }
            };
            // no owner may mean that git failed: the next time asks again
            if let (Some(key), Some(o)) = (&keys[i], &owner)
                && !o.is_unknown()
                && if asked {
                    now.as_ref().and_then(|h| h.key(abs, repo_path)).as_ref() == Some(key)
                } else {
                    moved(i)
                }
            {
                fresh.push((
                    repo_path.clone(),
                    Stored {
                        head: head.to_string(),
                        key: key.clone(),
                        owner: o.clone(),
                    },
                ));
            }
            self.memo.lock().unwrap().insert(file.to_string(), owner);
        }
        if !fresh.is_empty() {
            // an answer that cannot be stored is asked for again
            let _ = self.keep(repo, fresh);
        }
        failed.map_or(Ok(()), Err)
    }

    fn store_dir(&self) -> std::path::PathBuf {
        Path::new(&self.ws.root).join(SKIM_DIR).join("owners")
    }

    /// The stored answers by repo-relative path; none when the file is missing, torn or foreign.
    fn stored(&self) -> BTreeMap<String, Stored> {
        let read = || {
            let text = std::fs::read_to_string(self.store_dir().join(STORED)).ok()?;
            let v = js::parse_json(&text).ok()?;
            v.as_object()?
                .iter()
                .map(|(path, v)| Some((path.to_string(), Stored::from_js(v)?)))
                .collect::<Option<BTreeMap<_, _>>>()
        };
        read().unwrap_or_default()
    }

    /// Puts answers into the store, which is replaced as a whole: of two checks at once one may lose its answers.
    /// Those of files that are gone are dropped, and so are the files of one answer each that a skim before wrote.
    fn keep(&self, repo: &Repo, fresh: Vec<(String, Stored)>) -> std::io::Result<()> {
        let dir = self.store_dir();
        std::fs::create_dir_all(&dir)?;
        let mut all = self.stored();
        all.extend(fresh);
        all.retain(|path, _| Path::new(&repo.top).join(path).is_file());
        let mut o = Object::new();
        for (path, stored) in &all {
            o.insert(path.as_str().into(), stored.to_js());
        }
        crate::fsx::write_atomic(
            &dir.join(STORED),
            format!("{}\n", Value::Object(o).to_json()).as_bytes(),
        )?;
        for e in std::fs::read_dir(&dir)?.flatten() {
            if skim_core::re!(r"^[0-9a-f]{64}\.(json|owner)$")
                .test(&e.file_name().to_string_lossy())
                && e.file_type().is_ok_and(|t| t.is_file())
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Ok(())
    }

    fn blame(&self, repo: &Repo, abs: &str, repo_path: &str) -> Result<Option<Owner>, String> {
        if !Path::new(abs).is_file() {
            return Ok(None);
        }
        let out = match git(
            &repo.top,
            &[
                "blame",
                "--no-textconv",
                "--line-porcelain",
                "--",
                repo_path,
            ],
        ) {
            Ok(o) => o,
            Err(GitError::Failed(e)) => {
                // no owner when HEAD does not hold the file (untracked, outside the repo, no commit); not cached, as
                // the history may be there the next time
                let held = git(
                    &repo.top,
                    &[
                        "ls-tree",
                        "-z",
                        "--name-only",
                        "--full-tree",
                        "HEAD",
                        "--",
                        repo_path,
                    ],
                );
                let why = e.split_once("failed: ").map_or(e.as_str(), |x| x.1);
                return Ok((held == Ok(format!("{repo_path}\0"))).then(|| Owner {
                    owners: vec![],
                    source: UNKNOWN,
                    detail: format!(
                        "git blame could not read its history: {}",
                        why.lines().next().unwrap_or_default()
                    ),
                }));
            }
            Err(e) => return Err(e.to_string()),
        };
        let mut lines: Vec<(String, usize)> = Vec::new();
        let mut total = 0;
        for l in out.split('\n') {
            let Some(name) = l.strip_prefix("author ") else {
                continue;
            };
            if name == "Not Committed Yet" {
                continue;
            }
            total += 1;
            match lines.iter_mut().find(|(n, _)| n == name) {
                Some(e) => e.1 += 1,
                None => lines.push((name.to_string(), 1)),
            }
        }
        lines.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| js::cmp_utf16(&a.0, &b.0)));
        Ok(lines.first().map(|(name, n)| Owner {
            owners: vec![name.clone()],
            source: "blame",
            detail: format!("{n} of {total} committed lines"),
        }))
    }
}

/// Calls f with 0 to n - 1 on several threads, as each may wait for a process; the results in that order.
fn side_by_side<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let workers = std::thread::available_parallelism().map_or(1, |w| w.get().min(8));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::with_capacity(n));
    std::thread::scope(|scope| {
        for _ in 0..workers.min(n) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let out = f(i);
                    done.lock().unwrap().push((i, out));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, out)| out).collect()
}

/// The file of the stored answers in .skim/owners.
const STORED: &str = "stored.json";

/// An owner git blame found, with the commit it was asked at and the key of everything else (see History).
struct Stored {
    head: String,
    key: String,
    owner: Owner,
}

impl Stored {
    fn to_js(&self) -> Value {
        let mut o = Object::new();
        o.insert("head".into(), Value::str(self.head.clone()));
        o.insert("key".into(), Value::str(self.key.clone()));
        o.insert("owner".into(), self.owner.to_js());
        Value::Object(o)
    }

    fn from_js(v: &Value) -> Option<Stored> {
        let o = v.as_object()?;
        Some(Stored {
            head: o.get("head")?.as_str()?.to_string(),
            key: o.get("key")?.as_str()?.to_string(),
            owner: Owner::from_js(o.get("owner")?)?,
        })
    }
}

/// The commits from one back along first parents, and what each changed against its first parent. git blame hands all
/// lines of a file to the first parent when the file is the same there, so an answer of a commit on this chain holds
/// as long as no later one changed the file. The other parents do not matter then; an answer of a commit that is only
/// reached through them does not hold.
struct Chain {
    /// How many steps back each commit is.
    at: HashMap<String, usize>,
    /// Per repo-relative path how many steps back it was last changed.
    changed: HashMap<String, usize>,
}

impl Chain {
    /// How far back it is read, once for the answers of all commits; those of older ones are asked for again.
    const STEPS: &str = "1000";
    const TIME: Duration = Duration::from_secs(5);
    const BYTES: usize = 16 << 20;

    /// None when it cannot be read whole within the limits.
    fn read(repo: &Repo, head: &str) -> Option<Chain> {
        let args = [
            "log",
            "--first-parent",
            "--diff-merges=first-parent",
            "--raw",
            "-z",
            "--format=%H",
            "--no-renames",
            "--no-relative",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-n",
            Chain::STEPS,
            head,
            "--",
        ];
        let git = Hardened::new(&repo.top).ok()?;
        let out = git.bounded(&args, Chain::TIME, Chain::BYTES).ok()?;
        if out.code != Some(0) || out.stopped.is_some() {
            return None;
        }
        Chain::parse(&out.stdout)
    }

    /// A commit is its hash, a change ":<modes, blobs and status>" and then the path; each ends with a NUL.
    fn parse(text: &str) -> Option<Chain> {
        let (mut at, mut changed) = (HashMap::new(), HashMap::new());
        let mut fields = text.split_terminator('\0');
        while let Some(f) = fields.next() {
            if f.trim_start_matches('\n').starts_with(':') {
                let step = at.len().checked_sub(1)?;
                changed.entry(fields.next()?.to_string()).or_insert(step);
            } else if f.len() >= 40 && f.bytes().all(|b| b.is_ascii_hexdigit()) {
                at.insert(f.to_string(), at.len());
            } else {
                return None;
            }
        }
        Some(Chain { at, changed })
    }

    /// True when what git blame said of the path at an earlier commit is what it says now.
    fn keeps(&self, commit: &str, path: &str) -> bool {
        self.at
            .get(commit)
            .is_some_and(|then| self.changed.get(path).is_none_or(|step| step >= then))
    }
}

/// What a blame depends on besides the file: the commit, git and its configuration, and what gives commits other
/// parents or authors other names.
struct History {
    head: String,
    /// Of everything but the commit together: the configuration may hold a token, so it has no digest of its own.
    digest: String,
    /// Per repo-relative path its git attributes, which decide how the file compares with the committed one.
    attributes: HashMap<String, String>,
    /// Per repo-relative path its blobs in HEAD and in the index. A path that is not in both has none: what blame says
    /// of it depends on the rest of the index, where git looks for a rename.
    blobs: HashMap<String, String>,
}

/// A path of another repository or none.
fn is_outside(repo_path: &str) -> bool {
    repo_path.starts_with("../")
}

impl History {
    /// None when some of it cannot be read, or the configuration or the environment names a source that is not looked
    /// up here: then no stored answer may be taken.
    fn read(repo: &Repo, paths: &[&str]) -> Option<History> {
        let paths: Vec<&str> = paths.iter().copied().filter(|p| !is_outside(p)).collect();
        let mut variables: Vec<_> = std::env::vars_os()
            .filter(|(k, _)| k.to_string_lossy().starts_with("GIT_"))
            .collect();
        variables.sort();
        if paths.is_empty()
            || variables
                .iter()
                .any(|(k, _)| k == "GIT_REPLACE_REF_BASE" || k == "GIT_SHALLOW_FILE")
        {
            return None;
        }
        let git = Hardened::new(&repo.top).ok()?;
        let listed = format!("{}\0", paths.join("\0"));
        // one line per question
        let asked: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|p| !p.contains('\n'))
            .collect();
        let specs: String = asked
            .iter()
            .map(|p| format!("HEAD:{p}\n:0:{p}\n"))
            .collect();
        let calls: [(&[&str], &str); 6] = [
            (&["config", "--list", "-z", "--includes"], ""),
            (
                &[
                    "rev-parse",
                    "HEAD",
                    "--git-path",
                    "shallow",
                    "--git-path",
                    "info/grafts",
                    "--git-path",
                    "MERGE_HEAD",
                ],
                "",
            ),
            (&["for-each-ref", "refs/replace"], ""),
            (&["version"], ""),
            (&["check-attr", "-z", "-a", "--stdin"], &listed),
            (&["cat-file", "--batch-check=%(objectname)"], &specs),
        ];
        let [config, at, replaced, version, listed, found] = std::thread::scope(|scope| {
            calls
                .map(|(args, stdin)| scope.spawn(|| git.git_with(args, &[], stdin.as_bytes()).ok()))
                .map(|call| call.join().ok().flatten())
        });
        let (config, at, listed, found) = (config?, at?, listed?, found?);
        if config.split('\0').any(|e| {
            let key = e.split('\n').next().unwrap_or_default();
            ["mailmap.file", "mailmap.blob", "blame.ignorerevsfile"].contains(&key)
        }) {
            return None;
        }
        let mut lines = at.lines();
        let head = lines.next()?;
        let files: Vec<&str> = lines.chain([".mailmap"]).collect();
        if files.len() != 4 {
            return None;
        }
        let mut contents = Vec::new();
        for f in files {
            let path = Path::new(&repo.top).join(f);
            contents.push(match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() => Some(sha256_bytes(&std::fs::read(&path).ok()?)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                _ => return None,
            });
        }
        let mut attributes: HashMap<String, String> = HashMap::new();
        let fields: Vec<&str> = listed.split_terminator('\0').collect();
        for f in fields.chunks(3) {
            let [path, name, value] = f else { return None };
            attributes
                .entry(path.to_string())
                .or_default()
                .push_str(&format!("{name}={value}\0"));
        }
        let found: Vec<&str> = found.lines().collect();
        if found.len() != 2 * asked.len() {
            return None;
        }
        let blobs = asked
            .iter()
            .zip(found.chunks(2))
            .filter(|(_, two)| two.iter().all(|b| b.bytes().all(|c| c.is_ascii_hexdigit())))
            .map(|(path, two)| (path.to_string(), two.join(" ")))
            .collect();
        let all = (config, replaced?, version?, contents, variables);
        Some(History {
            head: head.to_string(),
            digest: sha256_bytes(format!("{all:?}").as_bytes()),
            attributes,
            blobs,
        })
    }

    /// The key of a file's stored answer, without the commit; None when the file cannot be read, is not in both HEAD
    /// and the index, or a filter, a program of its own, decides how it compares.
    fn key(&self, abs: &str, repo_path: &str) -> Option<String> {
        let attributes = self.attributes.get(repo_path).map_or("", String::as_str);
        if is_outside(repo_path) || attributes.split('\0').any(|a| a.starts_with("filter=")) {
            return None;
        }
        let blobs = self.blobs.get(repo_path)?;
        let content = sha256_bytes(&std::fs::read(abs).ok()?);
        Some(sha256_bytes(
            format!("{} {content} {blobs} {attributes}", self.digest).as_bytes(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::git_with;
    use crate::tmpdir::TmpDir;

    #[test]
    fn codeowners_patterns_follow_gitignore_anchoring() {
        let m = |p: &str, path: &str| codeowners_pattern(p).test(path);
        assert!(m("*.js", "a/b/c.js") && !m("*.js", "a/b/c.jsx"));
        assert!(m("/docs", "docs/a/b.md") && !m("/docs", "x/docs/a.md"));
        assert!(m("docs/", "x/docs/a.md") && m("docs/", "docs/a.md") && !m("docs/", "xdocs/a.md"));
        assert!(m("/src/*", "src/a.ts") && !m("/src/*", "src/deep/a.ts"));
        assert!(m("/src/**/a.ts", "src/a.ts") && m("/src/**/a.ts", "src/x/y/a.ts"));
        assert!(m("a?.ts", "x/a1.ts") && !m("a?.ts", "xa1.ts") && !m("a?.ts", "a/.ts"));
        assert!(m("/a+b(1).txt", "a+b(1).txt"));
    }

    fn git_ok(dir: &str, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Ann")
            .env("GIT_AUTHOR_EMAIL", "a@x")
            .env("GIT_COMMITTER_NAME", "Ann")
            .env("GIT_COMMITTER_EMAIL", "a@x")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn last_matching_rule_wins_blame_is_the_fallback_and_cached() {
        let root = TmpDir::new("owners");
        std::fs::create_dir_all(root.join(".github")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("package.json"), "{\"name\":\"p\"}\n").unwrap();
        std::fs::write(
            root.join(".github/CODEOWNERS"),
            "# c\n*.ts @team\n/src/vendor/ \n/src/a.ts @alice @bob\n",
        )
        .unwrap();
        std::fs::write(root.join("src/a.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(
            root.join("src/b.ts"),
            "export const b = 1;\nexport const c = 2;\n",
        )
        .unwrap();
        let dir = std::fs::canonicalize(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        git_ok(&dir, &["init", "-q"]);
        git_ok(&dir, &["add", "-A"]);
        git_ok(&dir, &["commit", "-q", "-m", "chore: init"]);
        let ws = crate::workspace::load_workspace(&dir).unwrap();
        let owners = Owners::new(&ws).unwrap();
        assert!(owners.has_codeowners());
        assert_eq!(
            owners.of("src/a.ts").unwrap().unwrap(),
            Owner {
                owners: vec!["@alice".into(), "@bob".into()],
                source: "codeowners",
                detail: ".github/CODEOWNERS:4".into()
            }
        );
        assert_eq!(owners.of("src/b.ts").unwrap().unwrap().owners, ["@team"]);
        // a rule without owners means unowned, with no blame fallback
        assert_eq!(owners.of("src/vendor/x.ts").unwrap(), None);
        assert_eq!(
            owners.declared("src/a.ts").unwrap().unwrap().source,
            "codeowners"
        );
        // a file no rule matches is not declared, and is not blamed to find that out
        assert_eq!(owners.declared("package.json").unwrap(), None);
        assert!(!root.join(".skim/owners").exists());

        std::fs::remove_file(root.join(".github/CODEOWNERS")).unwrap();
        let owners = Owners::new(&ws).unwrap();
        assert!(!owners.has_codeowners());
        let b = owners.of("src/b.ts").unwrap().unwrap();
        assert_eq!(
            (b.owners, b.source, b.detail.as_str()),
            (vec!["Ann".to_string()], "blame", "2 of 2 committed lines")
        );
        assert_eq!(owners.declared("src/b.ts").unwrap(), None);
        assert_eq!(
            std::fs::read_dir(root.join(".skim/owners"))
                .unwrap()
                .count(),
            1
        );
    }

    /// Whatever changes what git blame says while the file stays the same, the owner is that of a project without stored
    /// answers; an answer that still holds is taken from the store.
    #[test]
    fn a_stored_owner_is_taken_only_while_the_history_says_the_same() {
        let root = TmpDir::canonical("owners-history");
        let dir = root.str().to_string();
        let run = |args: &[&str]| git(&dir, args).unwrap().trim().to_string();
        let put = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
        let commit = |who: &str, more: &[&str]| {
            let author = format!("{who} <{who}@x>");
            run(&[&["commit", "-qa", "--author", &author], more].concat());
        };
        let ws = crate::workspace::load_workspace(&dir).unwrap();
        let ask = || Owners::new(&ws).unwrap().of("a.py").unwrap();
        let store = root.join(".skim/owners");
        let same = |what: &str| {
            let warm = ask();
            let _ = std::fs::remove_dir_all(&store);
            let cold = ask();
            assert_eq!(warm, cold, "{what}");
            cold.map_or(String::new(), |o| format!("{}, {}", o.owners[0], o.detail))
        };
        run(&["init", "-q"]);
        for (k, v) in [("user.name", "Ann"), ("user.email", "Ann@x")] {
            run(&["config", k, v]);
        }
        put("a.py", "a = 1\nb = 1\n");
        run(&["add", "a.py"]);
        assert_eq!(same("no commit yet"), "");
        commit("Ann", &["-m", "chore: a"]);
        assert_eq!(same("a first commit"), "Ann, 2 of 2 committed lines");
        put("a.py", "a = 1\nb = 2\nc = 3\n");
        assert_eq!(same("an edit"), "Ann, 1 of 1 committed lines");
        commit("Bob", &["-m", "chore: b"]);
        assert_eq!(same("the edit committed"), "Bob, 2 of 3 committed lines");
        commit("Cid", &["--amend", "--no-edit"]);
        assert_eq!(same("another author"), "Cid, 2 of 3 committed lines");

        // an answer that holds is not asked for again
        let stored = std::fs::read_dir(&store).unwrap().next().unwrap().unwrap();
        let text = std::fs::read_to_string(stored.path()).unwrap();
        std::fs::write(stored.path(), text.replace("Cid", "Stored")).unwrap();
        assert_eq!(ask().unwrap().owners, ["Stored"]);
        std::fs::remove_dir_all(&store).unwrap();

        let head = run(&["rev-parse", "HEAD"]);
        let (lf, crlf) = ("a = 1\nb = 2\nc = 3\n", "a = 1\r\nb = 2\r\nc = 3\r\n");
        put("a.py", "a = 1\nb = 2\nc = 3\nd = 4\n");
        run(&["add", "a.py"]);
        let tree = run(&["write-tree"]);
        let side = run(&["commit-tree", &tree, "-p", &head, "-m", "chore: side"]);
        run(&["reset", "-q"]);
        let merged = std::fs::read_to_string(root.join("a.py")).unwrap();
        let line = format!("{head}\n");
        put("map", "Dee <Dee@x> Cid <Cid@x>\n");
        let blob = run(&["hash-object", "-w", "map"]);
        put("ignored", &line);
        // the text of the file, a file or a setting (name, value) that comes and goes, and whether answers are stored
        for (text, name, value, kept) in [
            (lf, ".mailmap", "Dee <Dee@x> Cid <Cid@x>\n", true),
            (lf, ".git/shallow", &line, true),
            (lf, ".git/info/grafts", &line, true),
            (&merged, ".git/MERGE_HEAD", &format!("{side}\n"), true),
            (crlf, ".gitattributes", "*.py text\n", true),
            (crlf, ".git/info/attributes", "*.py text\n", true),
            (crlf, "core.autocrlf", "true", true),
            (lf, "mailmap.file", "map", false),
            (lf, "mailmap.blob", &blob, false),
            (lf, "blame.ignoreRevsFile", "ignored", false),
        ] {
            put("a.py", text);
            let before = same(name);
            let setting = !name.contains('/') && !name.starts_with('.');
            if setting {
                run(&["config", name, value]);
            } else {
                std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
                put(name, value);
            }
            assert_ne!(same(name), before, "{name} changes the answer");
            assert_eq!(store.exists(), kept, "{name}");
            if setting {
                run(&["config", "--unset", name]);
            } else {
                std::fs::remove_file(root.join(name)).unwrap();
            }
            assert_eq!(same(name), before, "{name} is gone");
        }
        put("a.py", lf);
        let before = same("before a replaced commit");
        run(&["replace", "--graft", "HEAD"]);
        assert_ne!(same("a replaced commit"), before);

        // what a filter makes of the file is not known here
        put(".gitattributes", "*.py filter=own\n");
        same("a filter");
        assert!(!store.exists());
        std::fs::remove_file(root.join(".gitattributes")).unwrap();

        // the files of one answer each that a skim before wrote
        std::fs::create_dir_all(&store).unwrap();
        let old = ["json", "owner"].map(|end| format!("{}.{end}", "0".repeat(64)));
        for name in old.iter().map(String::as_str).chain(["notes.json"]) {
            std::fs::write(store.join(name), "null\n").unwrap();
        }
        ask();
        let mut left: Vec<_> = std::fs::read_dir(&store)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["notes.json", STORED]);
    }

    /// What is staged can change what git blame says while HEAD and the file stay the same.
    #[test]
    fn a_stored_owner_is_taken_only_while_the_index_says_the_same() {
        let root = TmpDir::canonical("owners-index");
        let dir = root.str().to_string();
        let run = |args: &[&str]| git(&dir, args).unwrap();
        let ws = crate::workspace::load_workspace(&dir).unwrap();
        let ask = |file: &str| Owners::new(&ws).unwrap().of(file).unwrap();
        let same = |file: &str| {
            let warm = ask(file);
            let _ = std::fs::remove_dir_all(root.join(".skim/owners"));
            assert_eq!(warm, ask(file), "{file}");
            warm.is_some()
        };
        run(&["init", "-q"]);
        for (k, v) in [("user.name", "Ann"), ("user.email", "Ann@x")] {
            run(&["config", k, v]);
        }
        std::fs::write(root.join("a.py"), "a = 1\r\nb = 2\r\n").unwrap();
        run(&["add", "a.py"]);
        run(&["commit", "-qm", "chore: a"]);

        run(&["mv", "a.py", "b.py"]);
        assert!(same("b.py"), "a staged rename");
        run(&["reset", "-q"]);
        assert!(!same("b.py"), "the same file, no longer staged");
        std::fs::rename(root.join("b.py"), root.join("a.py")).unwrap();

        // git leaves the line ends of a file alone while the staged one has the same
        run(&["config", "core.autocrlf", "true"]);
        assert!(same("a.py"), "line ends as staged");
        run(&["add", "--renormalize", "a.py"]);
        assert!(!same("a.py"), "other line ends staged");
    }

    /// A commit leaves the owners of the files it did not touch, on the chain of first parents only.
    #[test]
    fn a_stored_owner_outlives_commits_that_leave_its_file_alone() {
        let root = TmpDir::canonical("owners-chain");
        let dir = root.str().to_string();
        let clock = std::cell::Cell::new(1_700_000_000);
        let run = |args: &[&str]| {
            clock.set(clock.get() + 60);
            let date = format!("{} +0000", clock.get());
            let env = [
                ("GIT_COMMITTER_DATE", date.as_str()),
                ("GIT_AUTHOR_DATE", date.as_str()),
            ];
            git_with(&dir, args, &env, &[]).unwrap().trim().to_string()
        };
        let put = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
        let commit = |who: &str| {
            run(&["add", "-A"]);
            let author = format!("{who} <{who}@x>");
            run(&[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "chore: x",
                "--author",
                &author,
            ]);
        };
        let ws = crate::workspace::load_workspace(&dir).unwrap();
        let ask = |file: &str| {
            let owner = Owners::new(&ws).unwrap().of(file).unwrap();
            owner.map_or(String::new(), |o| o.owners.concat())
        };
        let file = root.join(".skim/owners").join(STORED);
        // a stored answer that is taken shows by its mark
        let mark = |who: &str| {
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains(&format!("\"{who}\"")), "{text}");
            std::fs::write(&file, text.replace(&format!("\"{who}\""), "\"Stored\"")).unwrap();
        };
        let forget = || std::fs::remove_file(&file).unwrap();
        run(&["init", "-q", "-b", "main"]);
        for (k, v) in [("user.name", "x"), ("user.email", "x@x")] {
            run(&["config", k, v]);
        }
        put(".gitignore", ".skim/\n");
        put("a.py", "a = 1\n");
        put("b.py", "b = 1\n");
        commit("Ann");
        assert_eq!((ask("a.py"), ask("b.py")), ("Ann".into(), "Ann".into()));

        mark("Ann");
        put("b.py", "b = 2\n");
        commit("Bob");
        commit("Bob");
        assert_eq!((ask("a.py"), ask("b.py")), ("Stored".into(), "Bob".into()));

        // the same text again, by another
        forget();
        assert_eq!(ask("a.py"), "Ann");
        mark("Ann");
        put("a.py", "a = 2\n");
        commit("Bob");
        put("a.py", "a = 1\n");
        commit("Cid");
        assert_eq!(ask("a.py"), "Cid");

        // a commit that is taken back
        mark("Cid");
        run(&["reset", "-q", "--hard", "HEAD~2"]);
        assert_eq!(ask("a.py"), "Ann");

        // both sides of a merge write the same text: the first parent's counts
        put("a.py", "a = 3\n");
        commit("Ann");
        run(&["checkout", "-q", "-b", "side", "HEAD^"]);
        put("a.py", "a = 3\n");
        commit("Dee");
        assert_eq!(ask("a.py"), "Dee");
        mark("Dee");
        run(&["checkout", "-q", "main"]);
        run(&["merge", "-q", "--no-ff", "-m", "chore: merge", "side"]);
        assert_eq!(ask("a.py"), "Ann");

        // an answer of a commit nobody knows, a store that is torn, and one of a file that is gone
        let text = std::fs::read_to_string(&file).unwrap();
        let head = run(&["rev-parse", "HEAD"]);
        std::fs::write(
            &file,
            text.replace(&head, &"0".repeat(40))
                .replace("Ann", "Stored"),
        )
        .unwrap();
        assert_eq!(ask("a.py"), "Ann");
        std::fs::write(&file, &text[..text.len() / 2]).unwrap();
        assert_eq!(ask("a.py"), "Ann");
        assert_eq!(ask("b.py"), "Bob");
        run(&["rm", "-q", "b.py"]);
        commit("Ann");
        assert_eq!(ask("a.py"), "Ann");
        assert!(!std::fs::read_to_string(&file).unwrap().contains("b.py"));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(ask("a.py"), "Ann", "nothing can be stored");
    }

    #[test]
    fn a_chain_is_read_exactly_or_not_at_all() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let text = format!("{a}\0\n:1 2 3 4 M\0{b}\0:1 2 3 4 A\0n\nl\0{b}\0\n:1 2 3 4 M\0c\0");
        let chain = Chain::parse(&text).unwrap();
        // the first change is of a file whose name is a hash
        assert_eq!((chain.at[&a], chain.at[&b]), (0, 1));
        assert!(!chain.keeps(&b, &b) && !chain.keeps(&b, "n\nl") && chain.keeps(&b, "c"));
        assert!(!chain.keeps(&"c".repeat(40), "c"));
        for torn in [&text[..text.len() - 3], "\n:1 2 3 4 M\0c\0", "fatal\0"] {
            assert!(Chain::parse(torn).is_none(), "{torn:?}");
        }
    }
}
