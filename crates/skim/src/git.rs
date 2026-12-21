//! git subprocess helpers (src/git.ts).

use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GitError {
    /// git ran and exited non-zero.
    #[error("{0}")]
    Failed(String),
    /// git could not be started.
    #[error("{0}")]
    Spawn(String),
}

/// Runs git in cwd; its stdout, or GitError::Failed with its trimmed stderr when it exits non-zero.
pub fn git(cwd: &str, args: &[&str]) -> Result<String, GitError> {
    git_with(cwd, args, &[], &[])
}

/// Settings that make git run a program while it only reads, whatever any config scope sets (the repository's own
/// .git/config and its includes too): the fsmonitor hook, hooks, an external diff and signature checks.
const PINNED: &[(&str, &str)] = &[
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("diff.external", ""),
    ("log.showSignature", "false"),
];

/// The overrides every git skim runs gets: PINNED, plus every filter and diff driver the configuration defines with
/// its programs emptied (clean, smudge and process filters then pass content through; a textconv or diff command a
/// command would still run fails it instead of running). Listing the configuration runs nothing. They travel as
/// GIT_CONFIG_COUNT entries, which name any driver, where a -c option cannot name one with "=" in its name.
fn overrides(cwd: &str) -> Result<Vec<(String, String)>, GitError> {
    let listing = run(
        cwd,
        &[
            "config",
            "--null",
            "--includes",
            "--get-regexp",
            r"^(filter|diff)\.",
        ],
        &[],
        &[],
    )?;
    let text = match listing {
        Ok(t) => t,
        // no such key, or no repository: only the user and system scopes, read the same way
        Err((1, _)) => String::new(),
        Err((_, e)) => return Err(GitError::Failed(format!("git config failed: {e}"))),
    };
    let mut out: Vec<(String, String)> = PINNED
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    for entry in text.split('\0') {
        let key = entry.split('\n').next().unwrap_or("");
        // section.subsection.variable: the subsection (the driver name) may hold dots and keeps its case
        let (Some(dot), Some(last)) = (key.find('.'), key.rfind('.')) else {
            continue;
        };
        if last <= dot {
            continue;
        }
        let (section, driver) = (&key[..dot], &key[dot + 1..last]);
        let emptied: &[(&str, &str)] = match section {
            "filter" => &[
                ("clean", ""),
                ("smudge", ""),
                ("process", ""),
                ("required", "false"),
            ],
            "diff" => &[("textconv", ""), ("command", "")],
            _ => continue,
        };
        for (variable, value) in emptied {
            let k = format!("{section}.{driver}.{variable}");
            if !out.iter().any(|(x, _)| *x == k) {
                out.push((k, value.to_string()));
            }
        }
    }
    Ok(out)
}

/// git with extra environment variables and bytes on stdin (a private GIT_INDEX_FILE and its entries). Every call is
/// hardened (see overrides) and takes no optional lock, so git neither runs the repository's programs nor refreshes
/// its index.
pub fn git_with(
    cwd: &str,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: &[u8],
) -> Result<String, GitError> {
    Hardened::new(cwd)?.git_with(args, env, stdin)
}

/// The overrides of one repository read once, for git calls made one right after another (each listing is a git
/// process of its own). Every call through it is hardened as git_with's are; the configuration is read when it is
/// made, so hold it only across adjacent calls, never across a wait.
pub struct Hardened {
    cwd: String,
    env: Vec<(String, String)>,
}

impl Hardened {
    pub fn new(cwd: &str) -> Result<Hardened, GitError> {
        let pinned = overrides(cwd)?;
        let mut env: Vec<(String, String)> =
            vec![("GIT_CONFIG_COUNT".into(), pinned.len().to_string())];
        for (i, (k, v)) in pinned.into_iter().enumerate() {
            env.push((format!("GIT_CONFIG_KEY_{i}"), k));
            env.push((format!("GIT_CONFIG_VALUE_{i}"), v));
        }
        Ok(Hardened {
            cwd: cwd.to_string(),
            env,
        })
    }

    pub fn git(&self, args: &[&str]) -> Result<String, GitError> {
        self.git_with(args, &[], &[])
    }

    /// Trimmed stdout, or None when git exits non-zero.
    pub fn try_git(&self, args: &[&str]) -> Result<Option<String>, GitError> {
        match self.git(args) {
            Ok(s) => Ok(Some(skim_core::js::trim(&s).to_string())),
            Err(GitError::Failed(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn git_with(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        stdin: &[u8],
    ) -> Result<String, GitError> {
        let all: Vec<(&str, &str)> = self
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain(env.iter().copied())
            .collect();
        run(&self.cwd, args, &all, stdin)?.map_err(|(_, stderr)| {
            GitError::Failed(format!("git {} failed: {stderr}", args.join(" ")))
        })
    }
}

/// One git process: its stdout, or its exit code and trimmed stderr.
#[allow(clippy::type_complexity)]
fn run(
    cwd: &str,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: &[u8],
) -> Result<Result<String, (i32, String)>, GitError> {
    let spawn_error = || {
        GitError::Spawn(if std::path::Path::new(cwd).is_dir() {
            "Executable not found in $PATH: \"git\"".into()
        } else {
            "ENOENT: no such file or directory, posix_spawn 'git'".into()
        })
    };
    let has_stdin = !stdin.is_empty();
    let mut child = Command::new("git")
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .envs(env.iter().copied())
        .current_dir(cwd)
        .stdin(if has_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| spawn_error())?;
    let writer = if has_stdin {
        let mut input = child.stdin.take().expect("piped stdin");
        // fed from a thread: git may fill its output pipes before it reads all of its input
        let feed = stdin.to_vec();
        Some(std::thread::spawn(move || {
            use std::io::Write;
            let _ = input.write_all(&feed);
        }))
    } else {
        None
    };
    let r = child.wait_with_output().map_err(|_| spawn_error())?;
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    if !r.status.success() {
        return Ok(Err((
            r.status.code().unwrap_or(-1),
            skim_core::js::trim(&String::from_utf8_lossy(&r.stderr)).to_string(),
        )));
    }
    Ok(Ok(String::from_utf8_lossy(&r.stdout).into_owned()))
}

/// Trimmed stdout, or None when git exits non-zero.
pub fn try_git(cwd: &str, args: &[&str]) -> Result<Option<String>, GitError> {
    match git(cwd, args) {
        Ok(s) => Ok(Some(skim_core::js::trim(&s).to_string())),
        Err(GitError::Failed(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The git repository of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// Absolute real path of the git top level.
    pub top: String,
}

pub fn repo_of(root: &str) -> Result<Repo, GitError> {
    let Some(top) = try_git(root, &["rev-parse", "--show-toplevel"])? else {
        return Err(GitError::Failed(format!(
            "{root} is not inside a git repository"
        )));
    };
    let real = std::fs::canonicalize(&top).map_err(|e| GitError::Spawn(e.to_string()))?;
    Ok(Repo {
        top: real.to_string_lossy().into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;

    /// Every filter and diff driver any scope defines, an included file's and one whose name holds "=" or a dot too,
    /// has each program it may run emptied; other keys of a driver are left alone.
    #[test]
    fn every_configured_driver_has_its_programs_emptied() {
        let dir = TmpDir::new("git-drivers");
        let d = dir.to_string_lossy().into_owned();
        git(&d, &["init", "-q"]).unwrap();
        let inc = dir.join("inc.cfg");
        std::fs::write(&inc, "[diff \"Inc\"]\n\ttextconv = cat\n").unwrap();
        for (k, v) in [
            ("filter.a=b.clean", "x"),
            ("filter.v1.2.smudge", "x"),
            ("diff.d.command", "x"),
            ("diff.d.cachetextconv", "true"),
            ("include.path", inc.to_str().unwrap()),
        ] {
            git(&d, &["config", k, v]).unwrap();
        }
        let got = overrides(&d).unwrap();
        let mut drivers: Vec<(String, String)> = got[PINNED.len()..].to_vec();
        drivers.sort();
        let want = |s: &str, n: &str, vars: &[(&str, &str)]| {
            vars.iter()
                .map(|(k, v)| (format!("{s}.{n}.{k}"), v.to_string()))
                .collect::<Vec<_>>()
        };
        let filter = [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ];
        let diff = [("textconv", ""), ("command", "")];
        let mut expected = [
            want("filter", "a=b", &filter),
            want("filter", "v1.2", &filter),
            want("diff", "d", &diff),
            want("diff", "Inc", &diff),
        ]
        .concat();
        expected.sort();
        assert_eq!(drivers, expected);
    }

    #[test]
    fn errors_match_reference() {
        let dir = TmpDir::new("git");
        let d = dir.to_string_lossy().into_owned();
        assert_eq!(
            repo_of(&d).unwrap_err().to_string(),
            format!("{d} is not inside a git repository")
        );
        assert_eq!(
            git(&d, &["log", "x"]).unwrap_err().to_string(),
            "git log x failed: fatal: not a git repository (or any of the parent directories): .git"
        );
        assert_eq!(try_git(&d, &["status"]), Ok(None));
        assert_eq!(
            overrides(&d).unwrap(),
            PINNED
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>(),
            "outside a repository only the pinned settings"
        );
        assert_eq!(
            git("/nonexistent-skim", &["status"])
                .unwrap_err()
                .to_string(),
            "ENOENT: no such file or directory, posix_spawn 'git'"
        );
    }

    #[test]
    fn spawned_git_takes_no_optional_locks_and_feeds_non_empty_stdin() {
        let dir = TmpDir::new("git-locks-stdin");
        let d = dir.to_string_lossy().into_owned();
        git(&d, &["init", "-q"]).unwrap();
        // A pre-existing index.lock blocks git status when optional locks are enabled;
        // with GIT_OPTIONAL_LOCKS=0 git skips taking the optional lock and succeeds.
        std::fs::write(dir.join(".git/index.lock"), b"held").unwrap();
        assert!(git(&d, &["status", "--porcelain"]).is_ok());

        // Non-empty stdin still streams through the writer thread.
        let hash = git_with(&d, &["hash-object", "--stdin"], &[], b"hello world\n").unwrap();
        assert_eq!(hash.trim(), "3b18e512dba79e4c8300dd08aeb37f8e728b8dad");
    }
}
