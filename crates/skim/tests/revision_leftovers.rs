//! What a build of a revision index leaves when it is killed, and who removes it. Every test has a temporary directory
//! of its own, so no other build is met.

mod support;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use support::{BIN, Fixture, skim_env};

/// Two projects with an edit, a temporary directory they share, and a git that stops a build that has its sources.
struct Bench {
    one: Fixture,
    two: Fixture,
    dir: PathBuf,
}

impl Bench {
    fn new() -> Bench {
        let (one, two) = (Fixture::new("app"), Fixture::new("app"));
        let dir = PathBuf::from(format!("{}.bench", one.path()));
        for d in ["tmp", "bin"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let git = dir.join("bin/git");
        std::fs::write(
            &git,
            "#!/bin/sh\ncase \"$PWD\" in */skim-source-*)\n: > \"$GATE.reached\"\nn=0\n\
             while [ -e \"$GATE\" ] && [ $n -lt 1200 ]; do sleep 0.1; n=$((n+1)); done;;\nesac\n\
             PATH=\"$REAL_PATH\" exec git \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        for fx in [&one, &two] {
            fx.commit_all();
            // installed, not committed: a build links it into its source copy
            fx.git(&["rm", "-r", "-q", "--cached", "node_modules"]);
            fx.git(&["commit", "-q", "-m", "chore: untrack"]);
            std::fs::write(fx.root.join(".gitignore"), ".skim/\nnode_modules/\n").unwrap();
            let dep = fx.root.join("node_modules/dep");
            std::fs::create_dir_all(&dep).unwrap();
            std::fs::write(dep.join("index.js"), "module.exports = 1;\n").unwrap();
            std::fs::write(fx.root.join("src/late.ts"), "export const late = 1;\n").unwrap();
        }
        Bench { one, two, dir }
    }

    fn tmp(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    fn review(&self, fx: &Fixture) {
        let r = skim_env(
            &fx.root,
            &["review"],
            &[("TMPDIR", self.tmp().to_str().unwrap())],
        );
        assert_eq!(r.code, 0, "{}", r.stderr);
    }

    /// A review of the first project, stopped while it has a source copy and a partial file.
    fn stopped(&self) -> Child {
        let gate = self.dir.join("gate");
        std::fs::write(&gate, "").unwrap();
        let path = std::env::var("PATH").unwrap();
        let mut child = Command::new(BIN)
            .args(["review", "--root", self.one.path()])
            .env("TMPDIR", self.tmp())
            .env("GATE", &gate)
            .env("REAL_PATH", &path)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let since = Instant::now();
        while !self.dir.join("gate.reached").exists() {
            assert!(child.try_wait().unwrap().is_none(), "ended by itself");
            assert!(since.elapsed() < Duration::from_secs(60), "never got there");
            std::thread::sleep(Duration::from_millis(20));
        }
        child
    }

    /// Kills such a review; its process number.
    fn killed(&self) -> u32 {
        let mut child = self.stopped();
        child.kill().unwrap();
        child.wait().unwrap();
        self.go_on();
        assert_eq!(
            (names(&self.tmp()).len(), self.partials().is_empty()),
            (1, false)
        );
        child.id()
    }

    fn go_on(&self) {
        std::fs::remove_file(self.dir.join("gate")).unwrap();
    }

    fn partials(&self) -> Vec<String> {
        let mut all = names(&self.one.root.join(".skim"));
        all.retain(|n| n.contains(".partial"));
        all
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    all.sort();
    all
}

#[test]
fn the_next_review_removes_what_a_killed_one_left() {
    let b = Bench::new();
    // the other project has its base cached: its next review builds nothing and still looks
    b.review(&b.two);
    b.killed();
    let copy = b.tmp().join(&names(&b.tmp())[0]);
    let link = copy.join("tree/node_modules");
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    b.review(&b.two);
    assert_eq!(names(&b.tmp()), [""; 0]);
    assert!(
        b.one.root.join("node_modules/dep/index.js").exists(),
        "a link is removed, not what it names"
    );
    assert!(!b.partials().is_empty(), "those of another project stay");
    b.review(&b.one);
    assert_eq!(b.partials(), [""; 0]);
}

#[test]
fn a_dead_build_is_known_when_another_process_has_its_number() {
    let b = Bench::new();
    let dead = format!("{}-0-", b.killed());
    let running = format!("{}-0-", std::process::id());
    for dir in [b.tmp(), b.one.root.join(".skim")] {
        for name in names(&dir).iter().filter(|n| n.contains(&dead)) {
            std::fs::rename(dir.join(name), dir.join(name.replace(&dead, &running))).unwrap();
        }
    }
    assert!(b.partials().iter().all(|n| n.contains(&running)));
    b.review(&b.one);
    assert_eq!((names(&b.tmp()), b.partials()), (vec![], vec![]));
}

#[test]
fn a_running_build_loses_nothing() {
    let b = Bench::new();
    let mut child = b.stopped();
    let had = (names(&b.tmp()), b.partials());
    assert_eq!((had.0.len(), had.1.is_empty()), (1, false));
    let mode = std::fs::metadata(b.tmp().join(&had.0[0]))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700, "only its user may read the sources");
    // another project, and another process that builds the same revision
    b.review(&b.two);
    b.review(&b.one);
    assert_eq!((names(&b.tmp()), b.partials()), had);
    b.go_on();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!((names(&b.tmp()), b.partials()), (vec![], vec![]));
}

#[test]
fn only_a_copy_that_is_known_to_be_dead_is_removed() {
    let b = Bench::new();
    let tmp = b.tmp();
    let elsewhere = b.dir.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let kept = [
        // of a skim that held no lock
        "skim-revision-00000000-1-0",
        // not locked yet, or it cannot be
        "skim-source-00000000-1-0-1.new",
        "skim-source-mine",
    ];
    for d in kept {
        std::fs::create_dir(tmp.join(d)).unwrap();
    }
    symlink(&elsewhere, tmp.join("skim-source-00000000-1-0-2")).unwrap();
    std::fs::write(tmp.join("skim-source-00000000-1-0-3"), "a file").unwrap();
    // a removal that was cut short
    std::fs::create_dir(tmp.join("skim-source-00000000-1-0-4")).unwrap();
    b.review(&b.one);
    let mut want: Vec<&str> = kept.to_vec();
    want.extend(["skim-source-00000000-1-0-2", "skim-source-00000000-1-0-3"]);
    want.sort();
    assert_eq!(names(&tmp), want);
    assert!(elsewhere.exists());
}
