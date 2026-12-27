//! Owners of workspace files (src/rules/owners.ts): CODEOWNERS first, else the author of most committed lines.

use std::collections::HashMap;
use std::path::Path;

use crate::git::{GitError, Repo, git, repo_of};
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
        let owner = self.compute(file)?;
        self.memo
            .lock()
            .unwrap()
            .insert(file.to_string(), owner.clone());
        Ok(owner)
    }

    /// Computes the owners of many files at once (each blame is a git process); `of` then answers from the memo. A
    /// file whose owner fails is left for `of` to report.
    pub fn prefetch(&self, files: &[&str]) {
        let mut todo: Vec<&str> = files.to_vec();
        todo.sort_unstable();
        todo.dedup();
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(file) = todo.get(i) else { break };
                        let _ = self.of(file);
                    }
                });
            }
        });
    }

    fn compute(&self, file: &str) -> Result<Option<Owner>, String> {
        let abs = self.ws.abs_path(file)?;
        let repo_path = self.repo_path(&abs);
        if let Some(rule) = self.rule_of(&repo_path) {
            return Ok(self.owner_by(rule));
        }
        match &self.repo {
            Some(repo) => self.blame(repo, &abs, &repo_path),
            None => Ok(None),
        }
    }

    fn blame(&self, repo: &Repo, abs: &str, repo_path: &str) -> Result<Option<Owner>, String> {
        let Ok(content) = std::fs::read(abs) else {
            return Ok(None);
        };
        // JS keyed the cache by the latin1 decoding of the bytes: the same bytes hash the same here
        let latin1: String = content.iter().map(|&b| b as char).collect();
        let key =
            sha256_bytes(format!("{repo_path}\0{}", skim_core::model::sha256(&latin1)).as_bytes());
        let cache_path = Path::new(&self.ws.root)
            .join(SKIM_DIR)
            .join("owners")
            .join(format!("{key}.json"));
        if let Ok(text) = std::fs::read_to_string(&cache_path) {
            // a torn or foreign cache file is recomputed
            match js::parse_json(&text) {
                Ok(Value::Null) => return Ok(None),
                Ok(v) => {
                    if let Some(o) = Owner::from_js(&v) {
                        return Ok(Some(o));
                    }
                }
                Err(_) => {}
            }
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
        let owner = lines.first().map(|(name, n)| Owner {
            owners: vec![name.clone()],
            source: "blame",
            detail: format!("{n} of {total} committed lines"),
        });
        crate::fsx::mkdir_all(cache_path.parent().unwrap())?;
        let json = owner
            .as_ref()
            .map_or("null".to_string(), |o| o.to_js().to_json());
        crate::fsx::write_atomic(&cache_path, format!("{json}\n").as_bytes())
            .map_err(|e| crate::fsx::message(&e, "write", Some(&cache_path)))?;
        Ok(owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
