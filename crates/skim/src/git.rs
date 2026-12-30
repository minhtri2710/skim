//! git subprocess helpers (src/git.ts).

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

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

    /// git that stops at a time or output limit instead of running on. Its exit code is the caller's to read: git grep
    /// exits 1 when nothing matches, and prints what it could not read to stderr without failing.
    pub fn bounded(
        &self,
        args: &[&str],
        time: Duration,
        bytes: usize,
    ) -> Result<Bounded, GitError> {
        bounded(self.command(args), time, bytes).map_err(|e| GitError::Spawn(e.to_string()))
    }

    /// The same for a git that reads its questions from stdin: the bytes it wrote, all or as many as the limits let
    /// through.
    pub fn bounded_input(
        &self,
        args: &[&str],
        input: Vec<u8>,
        time: Duration,
        bytes: usize,
    ) -> Result<Vec<u8>, GitError> {
        run_bounded(self.command(args), Some(input), time, bytes)
            .map(|r| r.stdout)
            .map_err(|e| GitError::Spawn(e.to_string()))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = command(&self.cwd, args);
        command.envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        command
    }

    pub fn git_with(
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
            GitError::Failed(format!(
                "git {} failed: {}",
                args.join(" "),
                explained(&self.cwd, stderr)
            ))
        })
    }
}

/// What a bounded process wrote.
#[derive(Debug)]
pub struct Bounded {
    /// Its stdout; whole lines only when it was stopped.
    pub stdout: String,
    /// Its trimmed stderr, cut to MAX_STDERR.
    pub stderr: String,
    /// Its exit code; None when a limit stopped it or a signal ended it.
    pub code: Option<i32>,
    /// Which limit stopped it.
    pub stopped: Option<&'static str>,
}

const MAX_STDERR: usize = 4096;

/// Runs a process within limits and reads its stdout as text.
fn bounded(command: Command, time: Duration, bytes: usize) -> std::io::Result<Bounded> {
    let mut r = run_bounded(command, None, time, bytes)?;
    if r.stopped.is_some() {
        let whole = r
            .stdout
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |i| i + 1);
        r.stdout.truncate(whole);
    }
    Ok(Bounded {
        stdout: String::from_utf8_lossy(&r.stdout).into_owned(),
        stderr: r.stderr,
        code: r.code,
        stopped: r.stopped,
    })
}

struct Ran {
    stdout: Vec<u8>,
    stderr: String,
    code: Option<i32>,
    stopped: Option<&'static str>,
}

/// Runs a process until it ends, the time is up or it has written more than bytes, and reaps it. Both pipes are read at
/// once, so neither can fill up and hold it.
fn run_bounded(
    mut command: Command,
    input: Option<Vec<u8>>,
    time: Duration,
    bytes: usize,
) -> std::io::Result<Ran> {
    let deadline = Instant::now() + time;
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(input) = input {
        // written beside the reads, as a process may answer before it has read all; it fails when the process is gone
        let mut pipe = child.stdin.take().expect("piped");
        std::thread::spawn(move || {
            let _ = pipe.write_all(&input);
        });
    }
    let (done, ended) = mpsc::channel();
    let read = |mut pipe: Box<dyn Read + Send>, keep: usize, stop: bool| {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let (out, done) = (kept.clone(), done.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 65536];
            let mut over = false;
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let mut out = out.lock().expect("no panic while held");
                let room = keep - out.len();
                out.extend_from_slice(&chunk[..n.min(room)]);
                // stderr is read on past what is kept
                if n > room && stop {
                    over = true;
                    break;
                }
            }
            let _ = done.send(over);
        });
        kept
    };
    let stdout = read(Box::new(child.stdout.take().expect("piped")), bytes, true);
    let stderr = read(
        Box::new(child.stderr.take().expect("piped")),
        MAX_STDERR,
        false,
    );
    let mut stopped = None;
    for _ in 0..2 {
        match ended.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(false) => {}
            Ok(true) => {
                stopped = Some("output");
                break;
            }
            Err(_) => {
                stopped = Some("time");
                break;
            }
        }
    }
    // both pipes are closed: the process is ending, unless it closed them itself and runs on
    while stopped.is_none() && child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            stopped = Some("time");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if stopped.is_some() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let text = std::mem::take(&mut *stdout.lock().expect("no panic while held"));
    let errors = String::from_utf8_lossy(&stderr.lock().expect("no panic while held")).into_owned();
    Ok(Ran {
        stdout: text,
        stderr: skim_core::js::trim(&errors).to_string(),
        code: status.code().filter(|_| stopped.is_none()),
        stopped,
    })
}

/// How to get objects that cannot be read; None when the repository is not a partial clone.
pub fn fetch_hint(cwd: &str) -> Option<&'static str> {
    let promisor = r"^(remote\..*\.promisor|extensions\.partialclone)$";
    matches!(run(cwd, &["config", "--get-regexp", promisor], &[], &[]), Ok(Ok(_))).then_some(
        "this is a partial clone, and skim fetches nothing: if an object is missing, fetch the objects first with \"git fetch --refetch --no-filter\"",
    )
}

/// What git printed when it failed; in a partial clone its last line (it may print one per missing object) and how to
/// get the objects.
fn explained(cwd: &str, stderr: String) -> String {
    match fetch_hint(cwd) {
        Some(hint) => format!("{}\n{hint}", stderr.lines().last().unwrap_or_default()),
        None => stderr,
    }
}

/// git in cwd as every call here starts it. It fetches nothing, as a fetch runs the transport programs the
/// repository's configuration names: an object a partial clone lacks is unreadable (GIT_NO_LAZY_FETCH; a git that does
/// not know it is allowed no transport either). The unit tests see no global or system configuration of the machine.
fn command(cwd: &str, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .current_dir(cwd);
    #[cfg(test)]
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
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
    let mut child = command(cwd, args)
        .envs(env.iter().copied())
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

    /// A fetch would run the transport programs the repository's configuration names.
    #[test]
    fn an_object_a_partial_clone_lacks_is_not_fetched() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TmpDir::canonical("git-partial");
        let setup = |cwd: &str, args: &[&str]| {
            let done = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(dir.join(cwd))
                .output()
                .unwrap();
            assert!(done.status.success(), "git {args:?}: {done:?}");
        };
        setup("", &["init", "-q", "source"]);
        setup("source", &["config", "uploadpack.allowFilter", "true"]);
        for text in ["old\n", "new\n"] {
            std::fs::write(dir.join("source/a.txt"), text).unwrap();
            setup("source", &["add", "a.txt"]);
            setup("source", &["commit", "-qm", "chore: text"]);
        }
        let url = format!("file://{}/source", dir.str());
        setup("", &["clone", "-q", "--filter=blob:none", &url, "clone"]);
        let ran = dir.join("ran");
        let program = dir.join("upload-pack.sh");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\ntouch '{}'\nexec git-upload-pack \"$@\"\n",
                ran.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        setup(
            "clone",
            &[
                "config",
                "remote.origin.uploadpack",
                program.to_str().unwrap(),
            ],
        );
        let clone = dir.join("clone");
        let clone = clone.to_str().unwrap();
        assert_eq!(
            git(clone, &["cat-file", "blob", "HEAD:a.txt"]).unwrap(),
            "new\n"
        );
        let old = ["cat-file", "blob", "HEAD~1:a.txt"];
        let error = git(clone, &old).unwrap_err().to_string();
        assert!(!ran.exists(), "the repository's program ran");
        assert!(error.contains("partial clone"), "{error}");
        // the command the error names gets the object
        setup("clone", &["config", "--unset", "remote.origin.uploadpack"]);
        let fetch = error.split('"').nth(1).unwrap();
        setup("clone", &fetch.split(' ').skip(1).collect::<Vec<_>>());
        assert_eq!(git(clone, &old).unwrap(), "old\n");
    }

    fn shell(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    const LONG: Duration = Duration::from_secs(120);

    /// The limits are told apart by what stopped the process, never by how long it took, so load changes nothing.
    #[test]
    fn a_bounded_process_stops_at_its_limits_and_is_reaped() {
        let dir = TmpDir::new("git-bounded");
        let pid = dir.join("pid");
        let endless = format!(
            "echo $$ > '{}'; printf 'one\\ntw'; exec sleep 600",
            pid.display()
        );
        // the limit starts once the process has written what it will write
        let mut wait = Duration::from_millis(100);
        let r = loop {
            let r = bounded(shell(&endless), wait, 1000).unwrap();
            if !r.stdout.is_empty() {
                break r;
            }
            wait *= 2;
        };
        assert_eq!((r.stopped, r.code), (Some("time"), None));
        assert_eq!(r.stdout, "one\n", "a cut line is dropped");
        let id = std::fs::read_to_string(&pid).unwrap();
        assert!(
            !shell(&format!("kill -0 {} 2>/dev/null", id.trim()))
                .status()
                .unwrap()
                .success(),
            "the process is gone"
        );
        let r = bounded(shell("yes line"), LONG, 1003).unwrap();
        assert_eq!((r.stopped, r.code), (Some("output"), None));
        assert_eq!(r.stdout, "line\n".repeat(200));
        // exactly the limit is not over it
        let r = bounded(shell("printf '12345\\n'"), LONG, 6).unwrap();
        assert_eq!(
            (r.stopped, r.code, r.stdout.as_str()),
            (None, Some(0), "12345\n")
        );
    }

    #[test]
    fn a_bounded_process_is_read_on_both_pipes_and_keeps_its_exit_code() {
        let r = bounded(
            shell("yes err | head -c 1000000 >&2; yes out | head -c 1000000; exit 3"),
            LONG,
            1 << 20,
        )
        .unwrap();
        assert_eq!((r.stopped, r.code), (None, Some(3)));
        assert_eq!(r.stdout.len(), 1_000_000);
        assert!(r.stderr.starts_with("err\nerr") && r.stderr.len() <= MAX_STDERR);
        assert!(bounded(Command::new("/no/such/program"), LONG, 10).is_err());
    }

    /// More goes in and out than a pipe holds, and a process may end without reading.
    #[test]
    fn a_bounded_process_is_given_its_input_while_it_is_read() {
        let input = "line\n".repeat(200_000).into_bytes();
        let r = run_bounded(shell("cat"), Some(input.clone()), LONG, 1 << 20).unwrap();
        assert_eq!((r.stopped, r.code), (None, Some(0)));
        assert!(r.stdout == input);
        let r = run_bounded(shell("exit 4"), Some(input.clone()), LONG, 10).unwrap();
        assert_eq!((r.stopped, r.code), (None, Some(4)));
        let r = run_bounded(shell("cat"), Some(input), LONG, 10).unwrap();
        assert_eq!((r.stopped, r.stdout.len()), (Some("output"), 10));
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
