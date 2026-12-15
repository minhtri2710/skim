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
    let r = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| {
            GitError::Spawn(if std::path::Path::new(cwd).is_dir() {
                "Executable not found in $PATH: \"git\"".into()
            } else {
                "ENOENT: no such file or directory, posix_spawn 'git'".into()
            })
        })?;
    if !r.status.success() {
        return Err(GitError::Failed(format!(
            "git {} failed: {}",
            args.join(" "),
            crate::js::trim(&String::from_utf8_lossy(&r.stderr))
        )));
    }
    Ok(String::from_utf8_lossy(&r.stdout).into_owned())
}

/// Trimmed stdout, or None when git exits non-zero.
pub fn try_git(cwd: &str, args: &[&str]) -> Result<Option<String>, GitError> {
    match git(cwd, args) {
        Ok(s) => Ok(Some(crate::js::trim(&s).to_string())),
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

    #[test]
    fn errors_match_reference() {
        let dir = std::env::temp_dir().join(format!("skim-git-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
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
            git("/nonexistent-skim", &["status"])
                .unwrap_err()
                .to_string(),
            "ENOENT: no such file or directory, posix_spawn 'git'"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
